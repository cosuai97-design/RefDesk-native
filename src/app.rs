use crate::cache::{
    find_ffmpeg, is_supported_image, is_supported_video, load_dynamic_image, read_image_dimensions,
    TextureCache, Tier,
};
use crate::model::{
    ink_color, is_light, AssetKind, AssetMeta, Camera, CanvasItem, DupKeep, DupMode, GroupInfo,
    ItemKind, PerspectiveGuide, PortableConfig, QualMode, SlideshowMode, SplitMode, Tab, TidyMode,
    TidyOrder, ValueFilter, VpPoint, BG_PRESETS, GROUP_COLORS, NOTE_COLORS,
};
use crate::storage::{
    export_board_png, export_original_asset, import_legacy_json, load_portable_config, load_rdesk,
    open_with_os, portable_cache_dir, reveal_in_os, save_portable_config, save_rdesk,
};
use crate::tools::{
    apply_tidy_layout, draw_perspective_guide, extract_palette, scan_duplicates, DupScanResult,
    PaletteSwatch,
};
use arboard::{Clipboard, ImageData};
use crossbeam_channel::{bounded, Receiver};
use egui::{
    pos2, vec2, Align2, Color32, Context, FontId, Key, Mesh, Pos2, Rect, Sense, Shape, Stroke,
    StrokeKind, Vec2, WindowLevel,
};
use image::{ImageBuffer, Rgba};
use rayon::prelude::*;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};
use walkdir::WalkDir;

const ITEM_GAP: f32 = 8.0;
const GROUP_PAD: f32 = 22.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    Select,
    Pan,
}

enum DragState {
    Pan {
        pane: usize,
        start_screen: Pos2,
        start_cam_x: f32,
        start_cam_y: f32,
    },
    Move {
        pane: usize,
        start_world: Pos2,
        origins: Vec<(u64, f32, f32)>,
        pushed_undo: bool,
    },
    Scale {
        pane: usize,
        bounds: Rect,
        origins: Vec<(u64, f32, f32, f32, f32, Option<f32>)>,
        pushed_undo: bool,
    },
    VpDrag {
        item_id: u64,
        vp_idx: usize,
        pushed_undo: bool,
    },
    BoxSelect {
        pane: usize,
        start_screen: Pos2,
        cur_screen: Pos2,
        additive: bool,
    },
    SplitDivider,
}

struct NoteEditor {
    item_id: u64,
    text: String,
    color: [u8; 3],
    font_size: f32,
}

struct GroupEditor {
    group_id: u64,
    name: String,
    color: [u8; 3],
}

struct VideoThumbEditor {
    asset_id: u64,
    sec: f32,
}

struct TidySession {
    mode: TidyMode,
    order: TidyOrder,
    gap: f32,
    width_mult: f32,
    backup_items: Vec<CanvasItem>,
}

struct DupPanel {
    mode: DupMode,
    keep: DupKeep,
    threshold: u32,
    only_selection: bool,
    scanning: bool,
    rx: Option<Receiver<DupScanResult>>,
    result: Option<DupScanResult>,
}

struct Slideshow {
    ids: Vec<u64>,
    idx: usize,
    mode: SlideshowMode,
    paused: bool,
    random: bool,
    duration_sec: f32,
    elapsed: f32,
    last_tick: Instant,
    saved_camera: Camera,
    focus_zoom: f32,
    focus_pan: Vec2,
}

struct PaletteState {
    open: bool,
    last_sig: u64,
    swatches: Vec<PaletteSwatch>,
    img_count: usize,
}

struct InternalClip {
    items: Vec<CanvasItem>,
    assets: HashMap<u64, AssetMeta>,
    paste_n: i32,
}

pub struct RefDeskApp {
    tabs: Vec<Tab>,
    active_tab: usize,
    tab_seq: usize,
    next_id: u64,
    cache: TextureCache,
    cfg: PortableConfig,
    tool: Tool,
    locked: bool,
    pinned: bool,
    filter: ValueFilter,
    drag: Option<DragState>,
    space_held: bool,
    toast: Option<(String, Instant)>,
    note_editor: Option<NoteEditor>,
    group_editor: Option<GroupEditor>,
    vthumb_editor: Option<VideoThumbEditor>,
    tidy: Option<TidySession>,
    dup: Option<DupPanel>,
    ss: Option<Slideshow>,
    pal: PaletteState,
    search_open: bool,
    search_query: String,
    clip: InternalClip,
    split_mode: SplitMode,
    split_ratio: f32,
    split_tabs: [usize; 2],
    focused_pane: usize,
    rename_tab_idx: Option<usize>,
    rename_tab_buf: String,
    last_click: Option<(u64, Instant)>,
    last_pane_size: Vec2,
    nudge_undo_at: Instant,
}

impl RefDeskApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let cfg = load_portable_config();
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = Color32::from_rgb(18, 19, 22);
        visuals.window_fill = Color32::from_rgb(24, 26, 32);
        cc.egui_ctx.set_visuals(visuals);
        cc.egui_ctx.set_pixels_per_point(cfg.ui_scale.clamp(0.75, 1.5));

        let budget = cfg.cache_budget_mb;
        Self {
            tabs: vec![Tab::new("Papan 1".to_string())],
            active_tab: 0,
            tab_seq: 1,
            next_id: 1,
            cache: TextureCache::new(budget),
            cfg,
            tool: Tool::Select,
            locked: false,
            pinned: false,
            filter: ValueFilter::None,
            drag: None,
            space_held: false,
            toast: None,
            note_editor: None,
            group_editor: None,
            vthumb_editor: None,
            tidy: None,
            dup: None,
            ss: None,
            pal: PaletteState {
                open: false,
                last_sig: 0,
                swatches: Vec::new(),
                img_count: 0,
            },
            search_open: false,
            search_query: String::new(),
            clip: InternalClip {
                items: Vec::new(),
                assets: HashMap::new(),
                paste_n: 0,
            },
            split_mode: SplitMode::Off,
            split_ratio: 0.5,
            split_tabs: [0, 0],
            focused_pane: 0,
            rename_tab_idx: None,
            rename_tab_buf: String::new(),
            last_click: None,
            last_pane_size: vec2(1280.0, 720.0),
            nudge_undo_at: Instant::now() - Duration::from_secs(5),
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        id
    }

    fn toast(&mut self, msg: impl Into<String>, secs: f32) {
        self.toast = Some((msg.into(), Instant::now() + Duration::from_secs_f32(secs)));
    }

    fn active(&self) -> &Tab {
        &self.tabs[self.active_tab]
    }

    fn active_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active_tab]
    }

    fn persist_cfg(&self) {
        save_portable_config(&self.cfg);
    }

    fn add_tab(&mut self) {
        self.tab_seq += 1;
        self.tabs.push(Tab::new(format!("Papan {}", self.tab_seq)));
        self.active_tab = self.tabs.len() - 1;
        if self.split_mode != SplitMode::Off {
            self.split_tabs[self.focused_pane] = self.active_tab;
        }
        self.drag = None;
    }

    fn close_tab(&mut self, idx: usize) {
        if self.tabs.len() <= 1 {
            return;
        }
        self.tabs.remove(idx);
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        }
        for st in &mut self.split_tabs {
            if *st >= self.tabs.len() {
                *st = self.tabs.len() - 1;
            }
        }
        self.drag = None;
        self.prune_cache_to_all_tabs();
    }

    fn prune_cache_to_all_tabs(&mut self) {
        let mut valid = HashSet::new();
        for t in &self.tabs {
            for &id in t.assets.keys() {
                valid.insert(id);
            }
        }
        self.cache.remove_unused(&valid);
    }

    fn toggle_split(&mut self, mode: SplitMode) {
        if self.split_mode == mode {
            self.split_mode = SplitMode::Off;
        } else {
            let was_off = self.split_mode == SplitMode::Off;
            self.split_mode = mode;
            if was_off {
                self.split_tabs[0] = self.active_tab;
                self.split_tabs[1] = if self.tabs.len() > 1 {
                    (self.active_tab + 1) % self.tabs.len()
                } else {
                    self.active_tab
                };
                self.focused_pane = 0;
            }
        }
    }

    fn import_paths(&mut self, paths: Vec<PathBuf>, at_world: Option<Pos2>) {
        if self.locked {
            self.toast("Kanvas terkunci, buka dulu", 2.0);
            return;
        }

        for p in &paths {
            let ext = p
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.to_ascii_lowercase());
            if ext.as_deref() == Some("rdesk") {
                self.open_rdesk_path(p);
                return;
            }
            if matches!(ext.as_deref(), Some("refdesk" | "json")) {
                self.open_legacy_path(p);
                return;
            }
        }

        let mut media_files: Vec<(PathBuf, AssetKind)> = Vec::new();
        for p in paths {
            if p.is_dir() {
                for entry in WalkDir::new(&p).into_iter().filter_map(|e| e.ok()) {
                    let ep = entry.path();
                    if !ep.is_file() {
                        continue;
                    }
                    if is_supported_image(ep) {
                        media_files.push((ep.to_path_buf(), AssetKind::Image));
                    } else if is_supported_video(ep) {
                        media_files.push((ep.to_path_buf(), AssetKind::Video));
                    }
                }
            } else if p.is_file() {
                if is_supported_image(&p) {
                    media_files.push((p, AssetKind::Image));
                } else if is_supported_video(&p) {
                    media_files.push((p, AssetKind::Video));
                }
            }
        }

        if media_files.is_empty() {
            self.toast("Tidak ada file gambar/video didukung", 2.0);
            return;
        }

        let dims: Vec<(PathBuf, AssetKind, Option<(u32, u32)>)> = media_files
            .into_par_iter()
            .map(|(p, kind)| {
                let d = match kind {
                    AssetKind::Image => read_image_dimensions(&p),
                    AssetKind::Video => Some((640, 360)),
                };
                (p, kind, d)
            })
            .collect();

        let valid: Vec<(PathBuf, AssetKind, u32, u32)> = dims
            .into_iter()
            .filter_map(|(p, kind, d)| d.map(|(w, h)| (p, kind, w.max(1), h.max(1))))
            .collect();

        if valid.is_empty() {
            self.toast("Gagal membaca header media", 2.5);
            return;
        }

        let first_import = self.active().items.is_empty();
        let center = at_world.unwrap_or_else(|| {
            let cam = self.active().camera;
            cam.screen_to_world(
                pos2(self.last_pane_size.x * 0.5, self.last_pane_size.y * 0.5),
                Pos2::ZERO,
            )
        });

        let count = valid.len();
        let cols = (count as f32).sqrt().ceil().max(1.0) as usize;
        let avg_size = valid
            .iter()
            .map(|(_, _, w, h)| {
                let sc = (480.0 / (*w).max(*h) as f32).min(1.0);
                (*w as f32 * sc + *h as f32 * sc) * 0.5
            })
            .sum::<f32>()
            / count as f32;
        let rows = (count + cols - 1) / cols;
        let org_x = center.x - (cols as f32) * (avg_size + ITEM_GAP) * 0.5;
        let org_y = center.y - (rows as f32) * (avg_size + ITEM_GAP) * 0.5;

        let mut x = 0.0f32;
        let mut y = 0.0f32;
        let mut row_h = 0.0f32;
        let mut col = 0usize;
        let mut new_ids = Vec::with_capacity(count);

        self.active_mut().push_undo();

        for (path, kind, w, h) in valid {
            let asset_id = self.alloc_id();
            let item_id = self.alloc_id();
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("file")
                .to_string();

            let sc = (480.0 / w.max(h) as f32).min(1.0);
            let dw = (w as f32 * sc).max(16.0);
            let dh = (h as f32 * sc).max(16.0);

            if col == cols {
                col = 0;
                x = 0.0;
                y += row_h + ITEM_GAP;
                row_h = 0.0;
            }

            let tab = self.active_mut();
            tab.assets.insert(
                asset_id,
                AssetMeta {
                    id: asset_id,
                    name,
                    kind,
                    width: w,
                    height: h,
                    disk_path: Some(path),
                    archive_path: None,
                    archive_entry: None,
                    thumb_path: None,
                    video_thumb_sec: 0.5,
                },
            );
            tab.items.push(CanvasItem {
                id: item_id,
                x: org_x + x,
                y: org_y + y,
                w: dw,
                h: dh,
                rot_deg: 0,
                flip_h: false,
                flip_v: false,
                group_id: None,
                pf: None,
                kind: ItemKind::Media { asset_id },
            });
            new_ids.push(item_id);
            x += dw + ITEM_GAP;
            row_h = row_h.max(dh);
            col += 1;
        }

        let vp = self.last_pane_size;
        let tab = self.active_mut();
        tab.selected = new_ids.into_iter().collect();
        if first_import {
            let b = tab.all_bounds();
            tab.fit_rect(b, vp, 1.5);
            tab.mirror_camera = tab.camera;
        }
        self.toast(format!("{} file dimuat (disk-backed)", count), 2.5);
    }

    fn open_files_dialog(&mut self) {
        if let Some(files) = rfd::FileDialog::new()
            .add_filter(
                "Gambar & Video",
                &[
                    "png", "jpg", "jpeg", "webp", "gif", "bmp", "tif", "tiff", "mp4", "mkv",
                    "webm", "mov", "avi", "wmv", "m4v",
                ],
            )
            .pick_files()
        {
            self.import_paths(files, None);
        }
    }

    fn open_folder_dialog(&mut self) {
        if let Some(dir) = rfd::FileDialog::new().pick_folder() {
            self.import_paths(vec![dir], None);
        }
    }

    fn open_board_dialog(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("RefDesk Board", &["rdesk", "refdesk", "json"])
            .pick_file()
        {
            let ext = path
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.to_ascii_lowercase());
            if ext.as_deref() == Some("rdesk") {
                self.open_rdesk_path(&path);
            } else {
                self.open_legacy_path(&path);
            }
        }
    }

    fn open_rdesk_path(&mut self, path: &Path) {
        match load_rdesk(path) {
            Ok(mut tab) => {
                let max_item = tab.items.iter().map(|i| i.id).max().unwrap_or(0);
                let max_asset = tab.assets.keys().copied().max().unwrap_or(0);
                let max_group = tab.groups.keys().copied().max().unwrap_or(0);
                self.next_id = self
                    .next_id
                    .max(max_item.max(max_asset).max(max_group).saturating_add(1));

                let count = tab.items.len();
                if tab.camera.zoom <= 0.0 {
                    let b = tab.all_bounds();
                    tab.fit_rect(b, self.last_pane_size, 1.5);
                }
                if self.active().items.is_empty() && !self.active().dirty {
                    self.tabs[self.active_tab] = tab;
                } else {
                    self.tabs.push(tab);
                    self.active_tab = self.tabs.len() - 1;
                }
                self.toast(format!("{} item dimuat (.rdesk)", count), 2.5);
            }
            Err(e) => self.toast(format!("Gagal buka .rdesk: {}", e), 4.0),
        }
    }

    fn open_legacy_path(&mut self, path: &Path) {
        match import_legacy_json(path, self.next_id) {
            Ok((tab, next_id)) => {
                self.next_id = next_id;
                let count = tab.items.len();
                if self.active().items.is_empty() && !self.active().dirty {
                    self.tabs[self.active_tab] = tab;
                } else {
                    self.tabs.push(tab);
                    self.active_tab = self.tabs.len() - 1;
                }
                self.toast(
                    format!("{} item diimpor dari papan lama! Simpan ke .rdesk.", count),
                    3.5,
                );
            }
            Err(e) => self.toast(format!("Gagal impor papan lama: {}", e), 4.0),
        }
    }

    fn save_rdesk_dialog(&mut self, force_as: bool) {
        let existing = if !force_as {
            self.active().file_path.clone()
        } else {
            None
        };
        let target = match existing {
            Some(p) => Some(p),
            None => {
                let default_name = format!("{}.rdesk", self.active().name.replace(' ', "_"));
                rfd::FileDialog::new()
                    .set_file_name(&default_name)
                    .add_filter("RefDesk Board", &["rdesk"])
                    .save_file()
            }
        };
        if let Some(path) = target {
            match save_rdesk(self.active_mut(), &path) {
                Ok(()) => {
                    let name = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("Board")
                        .to_string();
                    self.active_mut().name = name;
                    self.toast("Tersimpan (.rdesk)", 2.2);
                }
                Err(e) => self.toast(format!("Gagal simpan: {}", e), 4.0),
            }
        }
    }

    fn export_png_dialog(&mut self) {
        let only_sel = !self.active().selected.is_empty();
        let default_name = format!("{}.png", self.active().name.replace(' ', "_"));
        if let Some(path) = rfd::FileDialog::new()
            .set_file_name(&default_name)
            .add_filter("PNG Image", &["png"])
            .save_file()
        {
            match export_board_png(self.active(), only_sel, self.cfg.bg_color, self.filter, &path) {
                Ok(()) => self.toast("Berhasil diekspor ke PNG", 2.4),
                Err(e) => self.toast(format!("Gagal ekspor PNG: {}", e), 4.0),
            }
        }
    }

    fn export_selected_original(&mut self) {
        let tab = self.active();
        let metas: Vec<AssetMeta> = tab
            .items
            .iter()
            .filter(|i| tab.selected.contains(&i.id))
            .filter_map(|i| i.asset_id().and_then(|id| tab.assets.get(&id)).cloned())
            .collect();
        if metas.is_empty() {
            return;
        }
        if metas.len() == 1 {
            let m = &metas[0];
            if let Some(out) = rfd::FileDialog::new().set_file_name(&m.name).save_file() {
                match export_original_asset(m, &out) {
                    Ok(()) => self.toast("File asli disimpan", 2.0),
                    Err(e) => self.toast(format!("Gagal simpan file: {}", e), 3.5),
                }
            }
        } else if let Some(dir) = rfd::FileDialog::new().pick_folder() {
            let mut ok = 0;
            for m in metas {
                let dst = dir.join(&m.name);
                if export_original_asset(&m, &dst).is_ok() {
                    ok += 1;
                }
            }
            self.toast(format!("{} file asli disimpan", ok), 2.5);
        }
    }

    fn copy_selected_to_clip(&mut self) {
        let tab = self.active();
        let rows: Vec<CanvasItem> = tab
            .items
            .iter()
            .filter(|i| tab.selected.contains(&i.id))
            .cloned()
            .collect();
        if rows.is_empty() {
            self.toast("Pilih item dulu", 1.5);
            return;
        }
        let mut amap = HashMap::new();
        for it in &rows {
            if let Some(aid) = it.asset_id() {
                if let Some(m) = tab.assets.get(&aid) {
                    amap.insert(aid, m.clone());
                }
            }
        }
        let count = rows.len();
        self.clip = InternalClip {
            items: rows,
            assets: amap,
            paste_n: 0,
        };
        // If single image, also copy to OS clipboard
        if count == 1 {
            if let Some(aid) = self.clip.items[0].asset_id() {
                if let Some(meta) = self.clip.assets.get(&aid) {
                    if meta.kind == AssetKind::Image {
                        if let Some(dyn_img) = load_dynamic_image(meta) {
                            let rgba = dyn_img.to_rgba8();
                            if let Ok(mut cb) = Clipboard::new() {
                                let _ = cb.set_image(ImageData {
                                    width: rgba.width() as usize,
                                    height: rgba.height() as usize,
                                    bytes: Cow::Owned(rgba.into_raw()),
                                });
                            }
                        }
                    }
                }
            }
        }
        self.toast(format!("{} item disalin", count), 1.6);
    }

    fn paste_from_clip(&mut self) {
        if self.locked {
            self.toast("Kanvas terkunci", 1.6);
            return;
        }
        // Check OS clipboard for an image first
        if let Ok(mut cb) = Clipboard::new() {
            if let Ok(img) = cb.get_image() {
                let w = img.width as u32;
                let h = img.height as u32;
                if let Some(buf) = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(w, h, img.bytes.into_owned()) {
                    let aid = self.alloc_id();
                    let out = portable_cache_dir().join(format!("clip_{}.png", aid));
                    if buf.save(&out).is_ok() {
                        let center = self.active().camera.screen_to_world(
                            pos2(self.last_pane_size.x * 0.5, self.last_pane_size.y * 0.5),
                            Pos2::ZERO,
                        );
                        let sc = (480.0 / w.max(h) as f32).min(1.0);
                        let dw = (w as f32 * sc).max(16.0);
                        let dh = (h as f32 * sc).max(16.0);
                        let item_id = self.alloc_id();
                        let tab = self.active_mut();
                        tab.push_undo();
                        tab.assets.insert(
                            aid,
                            AssetMeta {
                                id: aid,
                                name: format!("clipboard_{}.png", aid),
                                kind: AssetKind::Image,
                                width: w,
                                height: h,
                                disk_path: Some(out),
                                archive_path: None,
                                archive_entry: None,
                                thumb_path: None,
                                video_thumb_sec: 0.0,
                            },
                        );
                        tab.items.push(CanvasItem {
                            id: item_id,
                            x: center.x - dw * 0.5,
                            y: center.y - dh * 0.5,
                            w: dw,
                            h: dh,
                            rot_deg: 0,
                            flip_h: false,
                            flip_v: false,
                            group_id: None,
                            pf: None,
                            kind: ItemKind::Media { asset_id: aid },
                        });
                        tab.selected.clear();
                        tab.selected.insert(item_id);
                        self.toast("Gambar dari clipboard ditempel", 1.8);
                        return;
                    }
                }
            }
        }

        // Fallback to internal multi-tab clipboard
        if self.clip.items.is_empty() {
            return;
        }
        let off = (self.clip.paste_n as f32) * 24.0;
        self.clip.paste_n += 1;

        let mut min_x = f32::MAX;
        let mut min_y = f32::MAX;
        let mut max_x = f32::MIN;
        let mut max_y = f32::MIN;
        for it in &self.clip.items {
            min_x = min_x.min(it.x);
            min_y = min_y.min(it.y);
            max_x = max_x.max(it.x + it.w);
            max_y = max_y.max(it.y + it.h);
        }
        let cx_src = (min_x + max_x) * 0.5;
        let cy_src = (min_y + max_y) * 0.5;
        let dst_c = self.active().camera.screen_to_world(
            pos2(self.last_pane_size.x * 0.5, self.last_pane_size.y * 0.5),
            Pos2::ZERO,
        );

        let src_items = self.clip.items.clone();
        let src_assets = self.clip.assets.clone();
        self.active_mut().push_undo();
        let mut new_sel = HashSet::new();
        for mut it in src_items {
            it.id = self.alloc_id();
            it.x = it.x - cx_src + dst_c.x + off;
            it.y = it.y - cy_src + dst_c.y + off;
            it.group_id = None;
            if let ItemKind::Media { ref mut asset_id } = it.kind {
                if !self.active().assets.contains_key(asset_id) {
                    if let Some(m) = src_assets.get(asset_id) {
                        let new_aid = self.alloc_id();
                        let mut nm = m.clone();
                        nm.id = new_aid;
                        self.active_mut().assets.insert(new_aid, nm);
                        *asset_id = new_aid;
                    }
                }
            }
            new_sel.insert(it.id);
            self.active_mut().items.push(it);
        }
        self.active_mut().selected = new_sel;
    }

    fn add_note(&mut self, at_world: Option<Pos2>) {
        if self.locked {
            self.toast("Kanvas terkunci", 1.8);
            return;
        }
        let id = self.alloc_id();
        let cam = self.active().camera;
        let center = at_world.unwrap_or_else(|| {
            cam.screen_to_world(
                pos2(self.last_pane_size.x * 0.5, self.last_pane_size.y * 0.5),
                Pos2::ZERO,
            )
        });
        let k = (1.0 / cam.zoom).max(0.8);
        let tab = self.active_mut();
        let color = NOTE_COLORS[tab.next_note_color % 6];
        tab.next_note_color += 1;
        tab.push_undo();
        let w = 220.0 * k;
        let h = 150.0 * k;
        let fs = (18.0 * k).clamp(10.0, 200.0);
        tab.items.push(CanvasItem {
            id,
            x: center.x - w * 0.5,
            y: center.y - h * 0.5,
            w,
            h,
            rot_deg: 0,
            flip_h: false,
            flip_v: false,
            group_id: None,
            pf: None,
            kind: ItemKind::Note {
                text: String::new(),
                color,
                font_size: fs,
            },
        });
        tab.selected.clear();
        tab.selected.insert(id);
        self.note_editor = Some(NoteEditor {
            item_id: id,
            text: String::new(),
            color,
            font_size: fs,
        });
    }

    fn delete_selected(&mut self) {
        if self.locked || self.active().selected.is_empty() {
            return;
        }
        let tab = self.active_mut();
        tab.push_undo();
        let sel = tab.selected.clone();
        tab.items.retain(|i| !sel.contains(&i.id));
        tab.selected.clear();
        let used_groups: HashSet<u64> = tab.items.iter().filter_map(|i| i.group_id).collect();
        tab.groups.retain(|gid, _| used_groups.contains(gid));
    }

    fn duplicate_selected(&mut self) {
        if self.locked || self.active().selected.is_empty() {
            return;
        }
        let src: Vec<CanvasItem> = self
            .active()
            .items
            .iter()
            .filter(|i| self.active().selected.contains(&i.id))
            .cloned()
            .collect();
        if src.is_empty() {
            return;
        }
        self.active_mut().push_undo();
        let mut new_sel = HashSet::new();
        for mut it in src {
            it.id = self.alloc_id();
            it.x += 24.0;
            it.y += 24.0;
            it.group_id = None;
            new_sel.insert(it.id);
            self.active_mut().items.push(it);
        }
        self.active_mut().selected = new_sel;
    }

    fn rotate_selected(&mut self, delta_deg: i32) {
        if self.locked || self.active().selected.is_empty() {
            return;
        }
        let tab = self.active_mut();
        tab.push_undo();
        let cw = ((delta_deg % 360) + 360) % 360 == 90;
        for it in &mut tab.items {
            if tab.selected.contains(&it.id) && !it.is_note() {
                let cx = it.x + it.w * 0.5;
                let cy = it.y + it.h * 0.5;
                it.rot_deg = ((it.rot_deg + delta_deg) % 360 + 360) % 360;
                std::mem::swap(&mut it.w, &mut it.h);
                it.x = cx - it.w * 0.5;
                it.y = cy - it.h * 0.5;
                if let Some(ref mut pf) = it.pf {
                    for vp in &mut pf.vps {
                        *vp = if cw {
                            VpPoint { u: 1.0 - vp.v, v: vp.u }
                        } else {
                            VpPoint { u: vp.v, v: 1.0 - vp.u }
                        };
                    }
                }
            }
        }
    }

    fn flip_selected(&mut self, horiz: bool) {
        if self.locked || self.active().selected.is_empty() {
            return;
        }
        let tab = self.active_mut();
        tab.push_undo();
        for it in &mut tab.items {
            if tab.selected.contains(&it.id) && !it.is_note() {
                if horiz {
                    it.flip_h = !it.flip_h;
                } else {
                    it.flip_v = !it.flip_v;
                }
                if let Some(ref mut pf) = it.pf {
                    for vp in &mut pf.vps {
                        if horiz {
                            vp.u = 1.0 - vp.u;
                        } else {
                            vp.v = 1.0 - vp.v;
                        }
                    }
                }
            }
        }
    }

    fn nudge_selected(&mut self, dx: f32, dy: f32) {
        if self.locked || self.active().selected.is_empty() {
            return;
        }
        if Instant::now().duration_since(self.nudge_undo_at) > Duration::from_millis(600) {
            self.active_mut().push_undo();
        }
        self.nudge_undo_at = Instant::now();
        let tab = self.active_mut();
        for it in &mut tab.items {
            if tab.selected.contains(&it.id) {
                it.x += dx;
                it.y += dy;
            }
        }
    }

    fn order_selected(&mut self, front: bool) {
        if self.locked || self.active().selected.is_empty() {
            return;
        }
        let tab = self.active_mut();
        tab.push_undo();
        let sel_ref = &tab.selected;
        let (sel_items, other_items): (Vec<_>, Vec<_>) = tab
            .items
            .drain(..)
            .partition(|i| sel_ref.contains(&i.id));
        if front {
            tab.items.extend(other_items);
            tab.items.extend(sel_items);
        } else {
            tab.items.extend(sel_items);
            tab.items.extend(other_items);
        }
    }

    fn group_selected(&mut self) {
        if self.locked || self.active().selected.len() < 2 {
            self.toast("Pilih minimal 2 item untuk grup", 2.0);
            return;
        }
        let gid = self.alloc_id();
        let tab = self.active_mut();
        tab.push_undo();
        let color = GROUP_COLORS[tab.next_group_color % 8];
        tab.next_group_color += 1;
        tab.groups.insert(
            gid,
            GroupInfo {
                id: gid,
                name: "Grup".to_string(),
                color,
            },
        );
        for it in &mut tab.items {
            if tab.selected.contains(&it.id) {
                it.group_id = Some(gid);
            }
        }
        self.group_editor = Some(GroupEditor {
            group_id: gid,
            name: "Grup".to_string(),
            color,
        });
    }

    fn ungroup_selected(&mut self) {
        if self.locked {
            return;
        }
        let tab = self.active_mut();
        tab.push_undo();
        for it in &mut tab.items {
            if tab.selected.contains(&it.id) {
                it.group_id = None;
            }
        }
        let used: HashSet<u64> = tab.items.iter().filter_map(|i| i.group_id).collect();
        tab.groups.retain(|gid, _| used.contains(gid));
    }

    fn set_perspective_selected(&mut self, mode: u8) {
        if self.locked {
            return;
        }
        let tab = self.active_mut();
        if tab.selected.is_empty() {
            if mode == 0 {
                for it in &mut tab.items {
                    it.pf = None;
                }
            } else {
                self.toast("Pilih gambar dulu", 1.5);
            }
            return;
        }
        tab.push_undo();
        for it in &mut tab.items {
            if tab.selected.contains(&it.id) && !it.is_note() {
                if mode == 0 {
                    it.pf = None;
                } else {
                    it.pf = Some(PerspectiveGuide::default_for(mode));
                }
            }
        }
    }

    fn open_tidy(&mut self) {
        if self.locked || self.active().items.len() < 2 {
            return;
        }
        let backup_items = self.active().items.clone();
        self.tidy = Some(TidySession {
            mode: TidyMode::Justified,
            order: TidyOrder::Position,
            gap: 8.0,
            width_mult: 1.0,
            backup_items,
        });
        apply_tidy_layout(
            self.active_mut(),
            TidyMode::Justified,
            TidyOrder::Position,
            8.0,
            1.0,
        );
    }

    fn start_dup_scan(&mut self) {
        let Some(ref mut dp) = self.dup else {
            return;
        };
        let tab = &self.tabs[self.active_tab];
        let items: Vec<(u64, u64, usize, bool)> = tab
            .items
            .iter()
            .enumerate()
            .filter(|(_, i)| !dp.only_selection || tab.selected.contains(&i.id))
            .filter_map(|(z, i)| {
                let aid = i.asset_id()?;
                let m = tab.assets.get(&aid)?;
                if m.kind != AssetKind::Image {
                    return None;
                }
                Some((i.id, aid, z, i.group_id.is_some()))
            })
            .collect();
        let assets = tab.assets.clone();
        let mode = dp.mode;
        let keep = dp.keep;
        let thr = dp.threshold;
        let (tx, rx) = bounded(1);
        dp.scanning = true;
        dp.result = None;
        dp.rx = Some(rx);
        thread::spawn(move || {
            let res = scan_duplicates(items, assets, mode, keep, thr);
            let _ = tx.send(res);
        });
    }

    fn start_slideshow(&mut self) {
        let tab = self.active();
        let mut ids: Vec<u64> = tab
            .items
            .iter()
            .filter(|i| {
                !i.is_note() && (tab.selected.is_empty() || tab.selected.contains(&i.id))
            })
            .map(|i| i.id)
            .collect();
        if ids.is_empty() {
            self.toast("Belum ada gambar/video", 1.8);
            return;
        }
        if self.cfg.ss_random {
            shuffle_ids(&mut ids);
        }
        let saved_camera = tab.camera;
        let mode = if self.cfg.ss_focus_mode {
            SlideshowMode::Focus
        } else {
            SlideshowMode::Canvas
        };
        let first_id = ids[0];
        self.ss = Some(Slideshow {
            ids,
            idx: 0,
            mode,
            paused: false,
            random: self.cfg.ss_random,
            duration_sec: self.cfg.ss_duration_sec.max(1.0),
            elapsed: 0.0,
            last_tick: Instant::now(),
            saved_camera,
            focus_zoom: 1.0,
            focus_pan: Vec2::ZERO,
        });
        if mode == SlideshowMode::Canvas {
            self.fit_to_item(first_id, 3.0);
        }
    }

    fn stop_slideshow(&mut self) {
        if let Some(ss) = self.ss.take() {
            self.active_mut().camera = ss.saved_camera;
        }
    }

    fn step_slideshow(&mut self, delta: isize) {
        let (next_id, is_canvas) = {
            let Some(ref mut ss) = self.ss else {
                return;
            };
            let n = ss.ids.len() as isize;
            if n <= 0 {
                return;
            }
            let mut ni = (ss.idx as isize + delta) % n;
            if ni < 0 {
                ni += n;
            }
            ss.idx = ni as usize;
            ss.elapsed = 0.0;
            ss.focus_zoom = 1.0;
            ss.focus_pan = Vec2::ZERO;
            (ss.ids[ss.idx], ss.mode == SlideshowMode::Canvas)
        };
        if is_canvas {
            self.fit_to_item(next_id, 3.0);
        }
    }

    fn fit_to_item(&mut self, item_id: u64, max_zoom: f32) {
        let vp = self.last_pane_size;
        let tab = self.active_mut();
        if let Some(r) = tab.items.iter().find(|i| i.id == item_id).map(|i| i.world_rect()) {
            tab.fit_rect(Some(r), vp, max_zoom);
        }
    }

    fn set_filter(&mut self, f: ValueFilter) {
        self.filter = f;
        self.toast(format!("Filter: {}", f.label()), 1.2);
    }

    fn set_ui_scale(&mut self, ctx: &Context, scale: f32) {
        self.cfg.ui_scale = scale.clamp(0.75, 1.5);
        ctx.set_pixels_per_point(self.cfg.ui_scale);
        self.persist_cfg();
    }

    fn refresh_palette_if_needed(&mut self) {
        if !self.pal.open {
            return;
        }
        let tab = self.active();
        let mut sig = self.cfg.pal_count as u64 ^ ((self.cfg.pal_ignore_bg as u64) << 12);
        let mut metas = Vec::new();
        for it in &tab.items {
            if tab.selected.contains(&it.id) {
                if let Some(aid) = it.asset_id() {
                    if let Some(m) = tab.assets.get(&aid) {
                        sig = sig.wrapping_mul(31).wrapping_add(aid);
                        metas.push(m.clone());
                    }
                }
            }
        }
        if sig == self.pal.last_sig {
            return;
        }
        self.pal.last_sig = sig;
        self.pal.img_count = metas.len().min(40);
        self.pal.swatches = if metas.is_empty() {
            Vec::new()
        } else {
            extract_palette(&metas, self.cfg.pal_count, self.cfg.pal_ignore_bg)
        };
    }

    fn handle_shortcuts(&mut self, ctx: &Context) {
        if ctx.wants_keyboard_input() {
            return;
        }
        ctx.input(|i| {
            self.space_held = i.key_down(Key::Space);
        });

        let (ctrl, shift, alt, keys) = ctx.input(|i| {
            (
                i.modifiers.command || i.modifiers.ctrl,
                i.modifiers.shift,
                i.modifiers.alt,
                (
                    i.key_pressed(Key::Z),
                    i.key_pressed(Key::Y),
                    i.key_pressed(Key::A),
                    i.key_pressed(Key::C),
                    i.key_pressed(Key::X),
                    i.key_pressed(Key::V),
                    i.key_pressed(Key::D),
                    i.key_pressed(Key::G),
                    i.key_pressed(Key::K),
                    i.key_pressed(Key::S),
                    i.key_pressed(Key::O),
                    i.key_pressed(Key::T),
                    i.key_pressed(Key::W),
                    i.key_pressed(Key::F),
                    i.key_pressed(Key::L),
                    i.key_pressed(Key::R),
                    i.key_pressed(Key::H),
                    i.key_pressed(Key::Tab),
                    i.key_pressed(Key::F2),
                    i.key_pressed(Key::Escape),
                    i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace),
                    i.key_pressed(Key::ArrowLeft),
                    i.key_pressed(Key::ArrowRight),
                    i.key_pressed(Key::ArrowUp),
                    i.key_pressed(Key::ArrowDown),
                ),
            )
        });
        let (
            kz, ky, ka, kc, kx, kv, kd, kg, kk, ks, ko, kt, kw, kf, kl, kr, kh, ktab, kf2, kesc,
            kdel, klft, krgt, kup, kdn,
        ) = keys;

        if kesc {
            if self.search_open {
                self.search_open = false;
            } else if self.ss.is_some() {
                self.stop_slideshow();
            } else if let Some(t) = self.tidy.take() {
                self.active_mut().items = t.backup_items;
            } else if self.dup.is_some() {
                self.dup = None;
            }
            return;
        }

        if self.ss.is_some() {
            if klft {
                self.step_slideshow(-1);
            } else if krgt {
                self.step_slideshow(1);
            }
            return;
        }

        if ctrl && kz {
            if shift {
                self.active_mut().redo();
            } else {
                self.active_mut().undo();
            }
        } else if ctrl && ky {
            self.active_mut().redo();
        } else if ctrl && ka {
            let ids: HashSet<u64> = self.active().items.iter().map(|i| i.id).collect();
            self.active_mut().selected = ids;
        } else if ctrl && kc {
            self.copy_selected_to_clip();
        } else if ctrl && kx {
            self.copy_selected_to_clip();
            self.delete_selected();
        } else if ctrl && kv {
            self.paste_from_clip();
        } else if ctrl && kd {
            self.duplicate_selected();
        } else if ctrl && kg {
            self.group_selected();
        } else if ctrl && kk {
            self.search_open = true;
            self.search_query.clear();
        } else if ctrl && ks {
            self.save_rdesk_dialog(shift);
        } else if ctrl && ko {
            self.open_board_dialog();
        } else if ctrl && kt {
            self.add_tab();
        } else if ctrl && kw {
            let idx = self.active_tab;
            self.close_tab(idx);
        } else if ctrl && ktab && self.tabs.len() > 1 {
            let n = self.tabs.len();
            self.active_tab = if shift {
                (self.active_tab + n - 1) % n
            } else {
                (self.active_tab + 1) % n
            };
        } else if !ctrl && !alt && kg {
            let next = if self.filter == ValueFilter::Gray {
                ValueFilter::None
            } else {
                ValueFilter::Gray
            };
            self.set_filter(next);
        } else if !ctrl && !alt && kf {
            let vp = self.last_pane_size;
            let tab = self.active_mut();
            let rect = tab.selection_bounds().or_else(|| tab.all_bounds());
            tab.fit_rect(rect, vp, 2.0);
        } else if !ctrl && !alt && kl {
            self.locked = !self.locked;
            self.toast(
                if self.locked {
                    "Kanvas dikunci"
                } else {
                    "Kunci dibuka"
                },
                1.4,
            );
        } else if !ctrl && !alt && kr {
            self.rotate_selected(if shift { -90 } else { 90 });
        } else if alt && !ctrl && kh {
            self.flip_selected(true);
        } else if alt && !ctrl && kv {
            self.flip_selected(false);
        } else if kf2 {
            self.rename_tab_idx = Some(self.active_tab);
            self.rename_tab_buf = self.active().name.clone();
        } else if kdel {
            self.delete_selected();
        } else if !ctrl && !alt && (klft || krgt || kup || kdn) {
            let stp = if shift { 10.0 } else { 1.0 };
            let dx = if klft { -stp } else if krgt { stp } else { 0.0 };
            let dy = if kup { -stp } else if kdn { stp } else { 0.0 };
            self.nudge_selected(dx, dy);
        }

        // Alt+1..9 tab switching
        if alt && !ctrl {
            let nums = [
                Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7,
                Key::Num8, Key::Num9,
            ];
            for (k, key) in nums.iter().enumerate() {
                if ctx.input(|i| i.key_pressed(*key)) {
                    let target = if k == 8 {
                        self.tabs.len() - 1
                    } else {
                        k.min(self.tabs.len() - 1)
                    };
                    self.active_tab = target;
                }
            }
        }
    }

    fn handle_dropped_files(&mut self, ctx: &Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if !dropped.is_empty() {
            let ptr = ctx.input(|i| i.pointer.hover_pos());
            let at_world = ptr.map(|p| self.active().camera.screen_to_world(p, Pos2::ZERO));
            self.import_paths(dropped, at_world);
        }
    }

    fn draw_tab_bar(&mut self, ctx: &Context) {
        if !self.cfg.show_tab_bar {
            return;
        }
        egui::TopBottomPanel::top("tab_bar")
            .exact_height(30.0)
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(13, 14, 17))
                    .inner_margin(egui::Margin::symmetric(6, 3)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let mut select_idx = None;
                    let mut close_idx = None;
                    let mut start_rename = None;

                    for (idx, tab) in self.tabs.iter().enumerate() {
                        let active = idx == self.active_tab;
                        if self.rename_tab_idx == Some(idx) {
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.rename_tab_buf)
                                    .desired_width(110.0),
                            );
                            if resp.lost_focus() {
                                start_rename = Some(usize::MAX);
                            }
                            continue;
                        }
                        let label = if tab.dirty {
                            format!("● {}", tab.name)
                        } else {
                            tab.name.clone()
                        };
                        let bg = if active {
                            Color32::from_rgb(28, 31, 40)
                        } else {
                            Color32::TRANSPARENT
                        };
                        let fg = if active {
                            Color32::from_rgb(236, 238, 242)
                        } else {
                            Color32::from_rgb(138, 145, 158)
                        };
                        let resp = ui.add(
                            egui::Button::new(egui::RichText::new(label).color(fg).size(12.0))
                                .fill(bg)
                                .corner_radius(5.0),
                        );
                        if resp.clicked() {
                            select_idx = Some(idx);
                        }
                        if resp.double_clicked() {
                            start_rename = Some(idx);
                        }
                        if self.tabs.len() > 1
                            && ui
                                .small_button(egui::RichText::new("×").size(12.0).color(fg))
                                .clicked()
                        {
                            close_idx = Some(idx);
                        }
                    }

                    if let Some(i) = start_rename {
                        if i == usize::MAX {
                            if let Some(ridx) = self.rename_tab_idx.take() {
                                let trimmed = self.rename_tab_buf.trim().to_string();
                                if !trimmed.is_empty() && ridx < self.tabs.len() {
                                    self.tabs[ridx].name = trimmed;
                                }
                            }
                        } else {
                            self.rename_tab_idx = Some(i);
                            self.rename_tab_buf = self.tabs[i].name.clone();
                        }
                    }
                    if let Some(i) = select_idx {
                        self.active_tab = i;
                        if self.split_mode != SplitMode::Off {
                            self.split_tabs[self.focused_pane] = i;
                        }
                        self.drag = None;
                    }
                    if let Some(i) = close_idx {
                        self.close_tab(i);
                    }

                    if ui.button("+").on_hover_text("Tab baru (Ctrl+T)").clicked() {
                        self.add_tab();
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let pin_txt = if self.pinned { "📌 Pin" } else { "Pin" };
                        if ui
                            .selectable_label(self.pinned, pin_txt)
                            .on_hover_text("Selalu di atas")
                            .clicked()
                        {
                            self.pinned = !self.pinned;
                            ctx.send_viewport_cmd(egui::ViewportCommand::WindowLevel(
                                if self.pinned {
                                    WindowLevel::AlwaysOnTop
                                } else {
                                    WindowLevel::Normal
                                },
                            ));
                        }
                        if ui
                            .selectable_label(self.split_mode == SplitMode::Vertical, "═")
                            .on_hover_text("Split atas–bawah")
                            .clicked()
                        {
                            self.toggle_split(SplitMode::Vertical);
                        }
                        if ui
                            .selectable_label(self.split_mode == SplitMode::Horizontal, "║")
                            .on_hover_text("Split kiri–kanan")
                            .clicked()
                        {
                            self.toggle_split(SplitMode::Horizontal);
                        }

                        ui.menu_button("Menu", |ui| {
                            if ui.button("Tambah Gambar / Video…").clicked() {
                                ui.close_menu();
                                self.open_files_dialog();
                            }
                            if ui.button("Tambah Folder…").clicked() {
                                ui.close_menu();
                                self.open_folder_dialog();
                            }
                            if ui.button("Tambah Catatan").clicked() {
                                ui.close_menu();
                                self.add_note(None);
                            }
                            ui.separator();
                            if ui.button("Buka (.rdesk / .refdesk / .json)… (Ctrl+O)").clicked() {
                                ui.close_menu();
                                self.open_board_dialog();
                            }
                            if ui.button("Simpan (.rdesk) (Ctrl+S)").clicked() {
                                ui.close_menu();
                                self.save_rdesk_dialog(false);
                            }
                            if ui.button("Simpan Sebagai…").clicked() {
                                ui.close_menu();
                                self.save_rdesk_dialog(true);
                            }
                            if ui.button("Ekspor PNG…").clicked() {
                                ui.close_menu();
                                self.export_png_dialog();
                            }
                            ui.separator();
                            if ui.button("Cari Cepat… (Ctrl+K)").clicked() {
                                ui.close_menu();
                                self.search_open = true;
                                self.search_query.clear();
                            }
                            if ui.button("Tata Ulang (Tidy)…").clicked() {
                                ui.close_menu();
                                self.open_tidy();
                            }
                            if ui.button("Cari Duplikat…").clicked() {
                                ui.close_menu();
                                self.dup = Some(DupPanel {
                                    mode: DupMode::Exact,
                                    keep: DupKeep::BestRes,
                                    threshold: 6,
                                    only_selection: false,
                                    scanning: false,
                                    rx: None,
                                    result: None,
                                });
                                self.start_dup_scan();
                            }
                            if ui.button("Slideshow").clicked() {
                                ui.close_menu();
                                self.start_slideshow();
                            }
                            if ui.button("Palet Warna Dominan").clicked() {
                                ui.close_menu();
                                self.pal.open = !self.pal.open;
                                self.pal.last_sig = 0;
                            }
                            ui.separator();
                            ui.menu_button("Value & Filter", |ui| {
                                for f in [
                                    ValueFilter::None,
                                    ValueFilter::Gray,
                                    ValueFilter::V2,
                                    ValueFilter::V3,
                                    ValueFilter::V4,
                                ] {
                                    if ui.selectable_label(self.filter == f, f.label()).clicked() {
                                        self.set_filter(f);
                                        ui.close_menu();
                                    }
                                }
                            });
                            ui.menu_button("Perspektif (Pilihan)", |ui| {
                                for (m, lbl) in [(1, "1 Titik"), (2, "2 Titik"), (3, "3 Titik"), (4, "4 Titik Fisheye"), (0, "Hapus Garis")] {
                                    if ui.button(lbl).clicked() {
                                        self.set_perspective_selected(m);
                                        ui.close_menu();
                                    }
                                }
                            });
                            ui.separator();
                            ui.menu_button("Kualitas Render", |ui| {
                                for q in [QualMode::Low, QualMode::Normal, QualMode::High] {
                                    if ui.selectable_label(self.cfg.qual_mode == q, q.label()).clicked() {
                                        self.cfg.qual_mode = q;
                                        self.persist_cfg();
                                        ui.close_menu();
                                    }
                                }
                            });
                            ui.menu_button("Skala UI", |ui| {
                                for s in [0.75f32, 0.85, 1.0, 1.15] {
                                    if ui
                                        .selectable_label(
                                            (self.cfg.ui_scale - s).abs() < 0.02,
                                            format!("{}%", (s * 100.0).round() as i32),
                                        )
                                        .clicked()
                                    {
                                        self.set_ui_scale(ctx, s);
                                        ui.close_menu();
                                    }
                                }
                            });
                            ui.menu_button("Warna Latar", |ui| {
                                ui.horizontal(|ui| {
                                    for c in BG_PRESETS {
                                        let col = Color32::from_rgb(c[0], c[1], c[2]);
                                        let (r, resp) = ui.allocate_exact_size(vec2(22.0, 22.0), Sense::click());
                                        ui.painter().rect_filled(r, 4.0, col);
                                        if self.cfg.bg_color == c {
                                            ui.painter().rect_stroke(r, 4.0, Stroke::new(2.0, Color32::from_rgb(143, 164, 255)), StrokeKind::Outside);
                                        }
                                        if resp.clicked() {
                                            self.cfg.bg_color = c;
                                            self.persist_cfg();
                                            ui.close_menu();
                                        }
                                    }
                                });
                            });
                            ui.menu_button("Batas Cache RAM/VRAM", |ui| {
                                for mb in [128usize, 256, 384, 512, 768, 1024] {
                                    if ui.selectable_label(self.cache.budget_mb() == mb, format!("{} MB", mb)).clicked() {
                                        self.cfg.cache_budget_mb = mb;
                                        self.cache.set_budget_mb(mb);
                                        self.persist_cfg();
                                        ui.close_menu();
                                    }
                                }
                                ui.separator();
                                if ui.button("Kosongkan Cache Sekarang").clicked() {
                                    self.cache.purge_all();
                                    self.toast("Cache tekstur dikosongkan", 1.5);
                                    ui.close_menu();
                                }
                            });
                            if ui.checkbox(&mut self.cfg.show_grid, "Titik Grid").changed() {
                                self.persist_cfg();
                            }
                            ui.checkbox(&mut self.locked, "Kunci Kanvas (L)");
                            if ui.button("Sembunyikan Bilah Tab").clicked() {
                                self.cfg.show_tab_bar = false;
                                self.persist_cfg();
                                ui.close_menu();
                            }
                        });
                    });
                });
            });
    }

    fn draw_status_bar(&mut self, ctx: &Context) {
        egui::TopBottomPanel::bottom("status_bar")
            .exact_height(26.0)
            .frame(
                egui::Frame::new()
                    .fill(Color32::from_rgb(13, 14, 17))
                    .inner_margin(egui::Margin::symmetric(10, 2)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let zoom_pct = (self.active().camera.zoom * 100.0).round() as i32;
                    if ui.small_button("−").clicked() {
                        let vp = self.last_pane_size;
                        let nz = self.active().camera.zoom * 0.8;
                        self.active_mut()
                            .camera
                            .zoom_at(pos2(vp.x * 0.5, vp.y * 0.5), Pos2::ZERO, nz);
                    }
                    if ui
                        .small_button(format!("{}%", zoom_pct))
                        .on_hover_text("Reset ke 100%")
                        .clicked()
                    {
                        let vp = self.last_pane_size;
                        self.active_mut()
                            .camera
                            .zoom_at(pos2(vp.x * 0.5, vp.y * 0.5), Pos2::ZERO, 1.0);
                    }
                    if ui.small_button("+").clicked() {
                        let vp = self.last_pane_size;
                        let nz = self.active().camera.zoom * 1.25;
                        self.active_mut()
                            .camera
                            .zoom_at(pos2(vp.x * 0.5, vp.y * 0.5), Pos2::ZERO, nz);
                    }

                    ui.separator();
                    let tool_lbl = if self.tool == Tool::Select {
                        "Pilih"
                    } else {
                        "Geser"
                    };
                    if ui.selectable_label(self.tool == Tool::Pan, tool_lbl).clicked() {
                        self.tool = if self.tool == Tool::Select {
                            Tool::Pan
                        } else {
                            Tool::Select
                        };
                    }
                    if ui
                        .selectable_label(self.filter != ValueFilter::None, self.filter.label())
                        .on_hover_text("Toggle abu-abu (G)")
                        .clicked()
                    {
                        let next = if self.filter == ValueFilter::None {
                            ValueFilter::Gray
                        } else {
                            ValueFilter::None
                        };
                        self.set_filter(next);
                    }
                    if !self.cfg.show_tab_bar && ui.small_button("Tabs").clicked() {
                        self.cfg.show_tab_bar = true;
                        self.persist_cfg();
                    }

                    ui.separator();
                    let count = self.active().items.len();
                    let sel_n = self.active().selected.len();
                    let info = if sel_n > 0 {
                        format!("{} item ({} dipilih)", count, sel_n)
                    } else {
                        format!("{} item", count)
                    };
                    ui.label(
                        egui::RichText::new(info)
                            .size(11.5)
                            .color(Color32::from_rgb(160, 166, 178)),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let used_mb = self.cache.used_bytes as f64 / (1024.0 * 1024.0);
                        let budget_mb = self.cache.budget_mb();
                        let loaded = self.cache.loaded_count();
                        let q = self.cache.in_flight_count();
                        let cache_txt = if q > 0 {
                            format!(
                                "Tex: {:.1} / {} MB · {} aktif · decode {}",
                                used_mb, budget_mb, loaded, q
                            )
                        } else {
                            format!("Tex: {:.1} / {} MB · {} aktif", used_mb, budget_mb, loaded)
                        };
                        ui.label(
                            egui::RichText::new(cache_txt)
                                .size(11.0)
                                .color(Color32::from_rgb(138, 145, 158)),
                        );
                    });
                });
            });
    }

    fn draw_main_area(&mut self, ctx: &Context) {
        let bg = Color32::from_rgb(self.cfg.bg_color[0], self.cfg.bg_color[1], self.cfg.bg_color[2]);

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(bg))
            .show(ctx, |ui| {
                let full_rect = ui.available_rect_before_wrap();

                if self.split_mode == SplitMode::Off {
                    self.last_pane_size = full_rect.size();
                    self.render_pane(ctx, ui, 0, full_rect, self.active_tab, false);
                } else {
                    let div = 5.0f32;
                    let r = self.split_ratio.clamp(0.15, 0.85);
                    let (p0, p1, drect) = match self.split_mode {
                        SplitMode::Horizontal => {
                            let split_x = full_rect.min.x + full_rect.width() * r;
                            (
                                Rect::from_min_max(full_rect.min, pos2(split_x - div * 0.5, full_rect.max.y)),
                                Rect::from_min_max(pos2(split_x + div * 0.5, full_rect.min.y), full_rect.max),
                                Rect::from_min_max(pos2(split_x - div * 0.5, full_rect.min.y), pos2(split_x + div * 0.5, full_rect.max.y)),
                            )
                        }
                        SplitMode::Vertical => {
                            let split_y = full_rect.min.y + full_rect.height() * r;
                            (
                                Rect::from_min_max(full_rect.min, pos2(full_rect.max.x, split_y - div * 0.5)),
                                Rect::from_min_max(pos2(full_rect.min.x, split_y + div * 0.5), full_rect.max),
                                Rect::from_min_max(pos2(full_rect.min.x, split_y - div * 0.5), pos2(full_rect.max.x, split_y + div * 0.5)),
                            )
                        }
                        SplitMode::Off => unreachable!(),
                    };

                    let same = self.split_tabs[0] == self.split_tabs[1];
                    self.render_pane(ctx, ui, 0, p0, self.split_tabs[0], false);
                    self.render_pane(ctx, ui, 1, p1, self.split_tabs[1], same);

                    let dresp = ui.interact(drect, egui::Id::new("sp_div"), Sense::drag());
                    let dcol = if dresp.hovered() || dresp.dragged() {
                        Color32::from_rgb(143, 164, 255)
                    } else {
                        Color32::from_white_alpha(26)
                    };
                    ui.painter().rect_filled(drect, 0.0, dcol);
                    if dresp.dragged() {
                        if let Some(pos) = ctx.input(|i| i.pointer.interact_pos()) {
                            self.split_ratio = match self.split_mode {
                                SplitMode::Horizontal => ((pos.x - full_rect.min.x) / full_rect.width().max(1.0)).clamp(0.15, 0.85),
                                SplitMode::Vertical => ((pos.y - full_rect.min.y) / full_rect.height().max(1.0)).clamp(0.15, 0.85),
                                SplitMode::Off => 0.5,
                            };
                        }
                    }
                    if dresp.double_clicked() {
                        self.split_ratio = 0.5;
                    }
                }
            });
    }

    fn render_pane(
        &mut self,
        ctx: &Context,
        ui: &mut egui::Ui,
        pane_idx: usize,
        rect: Rect,
        tab_idx: usize,
        use_mirror_cam: bool,
    ) {
        let light_bg = is_light(self.cfg.bg_color);
        let origin = rect.min;
        let resp = ui.interact(
            rect,
            egui::Id::new(("canvas_pane", pane_idx)),
            Sense::click_and_drag(),
        );
        if resp.hovered() && ctx.input(|i| i.pointer.any_pressed()) {
            self.focused_pane = pane_idx;
            self.active_tab = tab_idx;
            self.last_pane_size = rect.size();
        }
        let painter = ui.painter_at(rect);

        let cam = if use_mirror_cam {
            self.tabs[tab_idx].mirror_camera
        } else {
            self.tabs[tab_idx].camera
        };

        // Adaptive dot grid
        if self.cfg.show_grid {
            let mut step = 32.0 * cam.zoom;
            while step < 14.0 {
                step *= 2.0;
            }
            while step > 110.0 {
                step *= 0.5;
            }
            let dot_col = if light_bg {
                Color32::from_black_alpha(32)
            } else {
                Color32::from_white_alpha(26)
            };
            let start_x = cam.x.rem_euclid(step);
            let start_y = cam.y.rem_euclid(step);
            let mut y = start_y;
            while y < rect.height() {
                let mut x = start_x;
                while x < rect.width() {
                    painter.circle_filled(pos2(origin.x + x, origin.y + y), 1.0, dot_col);
                    x += step;
                }
                y += step;
            }
        }

        // Scroll zoom
        if resp.hovered() {
            let scroll = ctx.input(|i| i.smooth_scroll_delta.y);
            if scroll.abs() > 0.01 {
                if let Some(ptr) = ctx.input(|i| i.pointer.hover_pos()) {
                    let t = &mut self.tabs[tab_idx];
                    let target_cam = if use_mirror_cam {
                        &mut t.mirror_camera
                    } else {
                        &mut t.camera
                    };
                    let nz = target_cam.zoom * (scroll * 0.0022).exp();
                    target_cam.zoom_at(ptr, origin, nz);
                }
            }
        }

        // Pointer drag/select handling (only on focused or hovered pane)
        if self.focused_pane == pane_idx || resp.hovered() {
            self.handle_pane_pointer(ctx, &resp, pane_idx, tab_idx, origin, use_mirror_cam);
        }

        let cam = if use_mirror_cam {
            self.tabs[tab_idx].mirror_camera
        } else {
            self.tabs[tab_idx].camera
        };

        // Groups
        let gboxes = self.tabs[tab_idx].group_boxes();
        for (gid, (world_r, count)) in &gboxes {
            let sr = Rect::from_min_max(
                cam.world_to_screen(pos2(world_r.min.x - GROUP_PAD, world_r.min.y - GROUP_PAD), origin),
                cam.world_to_screen(pos2(world_r.max.x + GROUP_PAD, world_r.max.y + GROUP_PAD), origin),
            );
            if !sr.intersects(rect) {
                continue;
            }
            let (gname, gc) = self.tabs[tab_idx]
                .groups
                .get(gid)
                .map(|g| (g.name.clone(), g.color))
                .unwrap_or_else(|| ("Grup".to_string(), GROUP_COLORS[0]));
            painter.rect_filled(sr, 10.0, Color32::from_rgba_unmultiplied(gc[0], gc[1], gc[2], 140));
            painter.rect_stroke(sr, 10.0, Stroke::new(1.0, Color32::from_white_alpha(38)), StrokeKind::Inside);
            if sr.width() > 36.0 {
                painter.text(
                    pos2(sr.min.x + 8.0, sr.min.y - 6.0),
                    Align2::LEFT_BOTTOM,
                    format!("{} · {}", gname, count),
                    FontId::proportional(12.0),
                    if light_bg { Color32::from_rgb(30, 30, 35) } else { Color32::from_rgb(220, 224, 232) },
                );
            }
        }

        // Viewport culling
        let mut visible: Vec<(usize, f32)> = Vec::new();
        for (idx, it) in self.tabs[tab_idx].items.iter().enumerate() {
            let sr = Rect::from_min_max(
                cam.world_to_screen(pos2(it.x, it.y), origin),
                cam.world_to_screen(pos2(it.x + it.w, it.y + it.h), origin),
            );
            if sr.intersects(rect) && sr.width() >= 1.5 && sr.height() >= 1.5 {
                visible.push((idx, sr.width() * sr.height()));
            }
        }

        let mut decode_order = visible.clone();
        decode_order.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        let mut requested_tex: HashMap<u64, Option<egui::TextureId>> = HashMap::new();
        let ppp = ctx.pixels_per_point();
        let qual = self.cfg.qual_mode;
        let filter = self.filter;
        {
            let tab = &self.tabs[tab_idx];
            for (idx, _) in decode_order {
                let it = &tab.items[idx];
                if let Some(asset_id) = it.asset_id() {
                    if let Some(meta) = tab.assets.get(&asset_id) {
                        let max_px = (it.w.max(it.h) * cam.zoom * ppp).max(1.0);
                        let tier = Tier::for_screen_px(max_px, qual);
                        let tid = self.cache.get_or_request(meta, tier, filter);
                        requested_tex.insert(asset_id, tid);
                    }
                }
            }
        }

        // Draw visible items + perspective guides
        let tab = &self.tabs[tab_idx];
        for (idx, _) in visible {
            let it = &tab.items[idx];
            let sr = Rect::from_min_max(
                cam.world_to_screen(pos2(it.x, it.y), origin),
                cam.world_to_screen(pos2(it.x + it.w, it.y + it.h), origin),
            );
            match &it.kind {
                ItemKind::Note { text, color, font_size } => {
                    painter.rect_filled(sr, 4.0, Color32::from_rgb(color[0], color[1], color[2]));
                    if sr.width() > 28.0 && sr.height() > 18.0 {
                        let display = if text.is_empty() { "Catatan kosong" } else { text.as_str() };
                        let fs = (font_size * cam.zoom).clamp(6.0, 120.0);
                        let clipped = painter.with_clip_rect(sr.shrink(6.0));
                        clipped.text(
                            pos2(sr.min.x + 8.0, sr.min.y + 8.0),
                            Align2::LEFT_TOP,
                            display,
                            FontId::proportional(fs),
                            ink_color(*color),
                        );
                    }
                }
                ItemKind::Media { asset_id } => {
                    let is_vid = tab.assets.get(asset_id).map(|m| m.kind == AssetKind::Video).unwrap_or(false);
                    if let Some(Some(tid)) = requested_tex.get(asset_id) {
                        draw_transformed_image(&painter, *tid, sr, it.rot_deg, it.flip_h, it.flip_v);
                    } else {
                        painter.rect_filled(sr, 2.0, Color32::from_rgb(32, 34, 42));
                        if sr.width() > 24.0 {
                            painter.rect_stroke(sr, 2.0, Stroke::new(1.0, Color32::from_white_alpha(20)), StrokeKind::Inside);
                        }
                    }
                    if is_vid && sr.width() > 36.0 {
                        let c = sr.center();
                        let rr = (sr.width().min(sr.height()) * 0.2).clamp(10.0, 20.0);
                        painter.circle_filled(c, rr, Color32::from_black_alpha(160));
                        painter.circle_stroke(c, rr, Stroke::new(1.4, Color32::from_white_alpha(180)));
                        painter.add(Shape::convex_polygon(
                            vec![
                                pos2(c.x - rr * 0.3, c.y - rr * 0.42),
                                pos2(c.x + rr * 0.46, c.y),
                                pos2(c.x - rr * 0.3, c.y + rr * 0.42),
                            ],
                            Color32::WHITE,
                            Stroke::NONE,
                        ));
                    }
                    if let Some(ref pf) = it.pf {
                        let show_h = !self.locked && tab.selected.contains(&it.id) && pane_idx == self.focused_pane;
                        draw_perspective_guide(&painter, sr, pf, show_h);
                    }
                }
            }
        }

        // Selection overlay
        if let Some(wb) = self.tabs[tab_idx].selection_bounds() {
            let accent = Color32::from_rgb(143, 164, 255);
            let sb = Rect::from_min_max(
                cam.world_to_screen(wb.min, origin),
                cam.world_to_screen(wb.max, origin),
            );
            painter.rect_stroke(sb, 2.0, Stroke::new(1.6, accent), StrokeKind::Outside);
            if !self.locked && pane_idx == self.focused_pane {
                painter.circle_filled(sb.max, 7.0, Color32::WHITE);
                painter.circle_stroke(sb.max, 7.0, Stroke::new(2.5, accent));
            }
        }

        // Box select
        if let Some(DragState::BoxSelect { pane, start_screen, cur_screen, .. }) = self.drag {
            if pane == pane_idx {
                let br = Rect::from_two_pos(start_screen, cur_screen);
                painter.rect_filled(br, 2.0, Color32::from_rgba_unmultiplied(143, 164, 255, 32));
                painter.rect_stroke(br, 2.0, Stroke::new(1.2, Color32::from_rgb(143, 164, 255)), StrokeKind::Inside);
            }
        }

        // Empty board hint
        if self.tabs[tab_idx].items.is_empty() {
            let title_col = if light_bg { Color32::from_rgb(30, 32, 36) } else { Color32::from_rgb(236, 238, 242) };
            let muted = if light_bg { Color32::from_rgb(90, 94, 102) } else { Color32::from_rgb(138, 145, 158) };
            painter.text(rect.center() - vec2(0.0, 14.0), Align2::CENTER_CENTER, "Papan kosong", FontId::proportional(18.0), title_col);
            painter.text(rect.center() + vec2(0.0, 12.0), Align2::CENTER_CENTER, "Seret gambar / video / folder ke sini, atau Ctrl+V dari clipboard", FontId::proportional(12.5), muted);
        }

        // Context menu
        resp.context_menu(|ui| {
            let has_sel = !self.active().selected.is_empty();
            let single_asset = if self.active().selected.len() == 1 {
                let sid = *self.active().selected.iter().next().unwrap();
                self.active()
                    .items
                    .iter()
                    .find(|i| i.id == sid)
                    .and_then(|i| i.asset_id())
                    .and_then(|aid| self.active().assets.get(&aid))
                    .cloned()
            } else {
                None
            };
            if let Some(ref m) = single_asset {
                if m.kind == AssetKind::Video {
                    if ui.button("Putar Video (Player OS)").clicked() {
                        ui.close_menu();
                        if let Some(ref p) = m.disk_path {
                            open_with_os(p);
                        } else {
                            self.toast("Simpan/ekspor video ke disk dulu untuk diputar", 2.4);
                        }
                    }
                    if ui.button("Pilih Frame Thumbnail…").clicked() {
                        ui.close_menu();
                        self.vthumb_editor = Some(VideoThumbEditor {
                            asset_id: m.id,
                            sec: m.video_thumb_sec,
                        });
                    }
                    ui.separator();
                }
            }
            if ui.button("Tambah Gambar / Video…").clicked() { ui.close_menu(); self.open_files_dialog(); }
            if ui.button("Tambah Folder…").clicked() { ui.close_menu(); self.open_folder_dialog(); }
            if ui.button("Tambah Catatan").clicked() {
                ui.close_menu();
                let ptr = ctx.input(|i| i.pointer.latest_pos());
                let wpos = ptr.map(|p| self.active().camera.screen_to_world(p, origin));
                self.add_note(wpos);
            }
            ui.separator();
            if ui.add_enabled(has_sel, egui::Button::new("Salin (Ctrl+C)")).clicked() { ui.close_menu(); self.copy_selected_to_clip(); }
            if ui.button("Tempel (Ctrl+V)").clicked() { ui.close_menu(); self.paste_from_clip(); }
            if ui.add_enabled(has_sel && !self.locked, egui::Button::new("Duplikat (Ctrl+D)")).clicked() { ui.close_menu(); self.duplicate_selected(); }
            if ui.add_enabled(has_sel && !self.locked, egui::Button::new("Putar 90° (R)")).clicked() { ui.close_menu(); self.rotate_selected(90); }
            if ui.add_enabled(has_sel && !self.locked, egui::Button::new("Balik Horizontal (Alt+H)")).clicked() { ui.close_menu(); self.flip_selected(true); }
            if ui.add_enabled(has_sel && !self.locked, egui::Button::new("Balik Vertikal (Alt+V)")).clicked() { ui.close_menu(); self.flip_selected(false); }
            ui.separator();
            ui.menu_button("Perspektif", |ui| {
                for (m, lbl) in [(1, "1 Titik"), (2, "2 Titik"), (3, "3 Titik"), (4, "4 Titik Fisheye"), (0, "Hapus Garis")] {
                    if ui.button(lbl).clicked() { self.set_perspective_selected(m); ui.close_menu(); }
                }
            });
            if ui.button("Palet Warna").clicked() { ui.close_menu(); self.pal.open = !self.pal.open; self.pal.last_sig = 0; }
            if ui.add_enabled(has_sel, egui::Button::new("Simpan File Asli…")).clicked() { ui.close_menu(); self.export_selected_original(); }
            if let Some(ref m) = single_asset {
                if let Some(ref dp) = m.disk_path {
                    if ui.button("Buka Lokasi File (Explorer)").clicked() {
                        ui.close_menu();
                        reveal_in_os(dp);
                    }
                }
            }
            ui.separator();
            if ui.add_enabled(has_sel && !self.locked, egui::Button::new("Ke Depan")).clicked() { ui.close_menu(); self.order_selected(true); }
            if ui.add_enabled(has_sel && !self.locked, egui::Button::new("Ke Belakang")).clicked() { ui.close_menu(); self.order_selected(false); }
            if ui.add_enabled(self.active().selected.len() >= 2 && !self.locked, egui::Button::new("Kelompokkan (Ctrl+G)")).clicked() { ui.close_menu(); self.group_selected(); }
            if ui.add_enabled(has_sel && !self.locked, egui::Button::new("Lepas dari Grup")).clicked() { ui.close_menu(); self.ungroup_selected(); }
            ui.separator();
            if ui.add_enabled(has_sel && !self.locked, egui::Button::new("Hapus (Del)")).clicked() { ui.close_menu(); self.delete_selected(); }
        });
    }

    fn handle_pane_pointer(
        &mut self,
        ctx: &Context,
        resp: &egui::Response,
        pane_idx: usize,
        tab_idx: usize,
        origin: Pos2,
        use_mirror_cam: bool,
    ) {
        let (ptr_pos, primary_down, middle_down, primary_pressed, primary_released, shift) =
            ctx.input(|i| {
                (
                    i.pointer.interact_pos().or_else(|| i.pointer.hover_pos()),
                    i.pointer.primary_down(),
                    i.pointer.middle_down(),
                    i.pointer.primary_pressed(),
                    i.pointer.primary_released(),
                    i.modifiers.shift || i.modifiers.ctrl || i.modifiers.command,
                )
            });
        let Some(pos) = ptr_pos else { return; };

        if self.drag.is_none() {
            if resp.hovered() && (middle_down || (primary_pressed && (self.space_held || self.tool == Tool::Pan))) {
                let cam = if use_mirror_cam {
                    self.tabs[tab_idx].mirror_camera
                } else {
                    self.tabs[tab_idx].camera
                };
                self.drag = Some(DragState::Pan {
                    pane: pane_idx,
                    start_screen: pos,
                    start_cam_x: cam.x,
                    start_cam_y: cam.y,
                });
                return;
            }
            if primary_pressed && resp.hovered() {
                let cam = if use_mirror_cam {
                    self.tabs[tab_idx].mirror_camera
                } else {
                    self.tabs[tab_idx].camera
                };

                // Perspective VP handle hit-test first
                if !self.locked {
                    for it in self.tabs[tab_idx].items.iter().rev() {
                        if !self.tabs[tab_idx].selected.contains(&it.id) {
                            continue;
                        }
                        if let Some(ref pf) = it.pf {
                            if pf.locked {
                                continue;
                            }
                            let sr = Rect::from_min_max(
                                cam.world_to_screen(pos2(it.x, it.y), origin),
                                cam.world_to_screen(pos2(it.x + it.w, it.y + it.h), origin),
                            );
                            for (k, v) in pf.vps.iter().enumerate() {
                                let vp_s = pos2(sr.min.x + v.u * sr.width(), sr.min.y + v.v * sr.height());
                                if pos.distance(vp_s) <= 12.0 {
                                    self.drag = Some(DragState::VpDrag {
                                        item_id: it.id,
                                        vp_idx: k,
                                        pushed_undo: false,
                                    });
                                    return;
                                }
                            }
                        }
                    }

                    // Scale handle hit-test
                    if let Some(wb) = self.tabs[tab_idx].selection_bounds() {
                        let hs = cam.world_to_screen(wb.max, origin);
                        if pos.distance(hs) <= 13.0 {
                            let origins = self.tabs[tab_idx]
                                .items
                                .iter()
                                .filter(|i| self.tabs[tab_idx].selected.contains(&i.id))
                                .map(|i| {
                                    let fs = match i.kind {
                                        ItemKind::Note { font_size, .. } => Some(font_size),
                                        ItemKind::Media { .. } => None,
                                    };
                                    (i.id, i.x, i.y, i.w, i.h, fs)
                                })
                                .collect();
                            self.drag = Some(DragState::Scale {
                                pane: pane_idx,
                                bounds: wb,
                                origins,
                                pushed_undo: false,
                            });
                            return;
                        }
                    }
                }

                // Item hit-test
                let wpos = cam.screen_to_world(pos, origin);
                let hit = self.tabs[tab_idx]
                    .items
                    .iter()
                    .rev()
                    .find(|i| i.world_rect().contains(wpos))
                    .map(|i| (i.id, i.group_id, i.is_note(), i.asset_id()));

                if let Some((hit_id, hit_gid, is_note, asset_id)) = hit {
                    let now = Instant::now();
                    if let Some((lid, lt)) = self.last_click {
                        if lid == hit_id && now.duration_since(lt) < Duration::from_millis(380) {
                            if is_note && !self.locked {
                                if let Some(it) = self.tabs[tab_idx].items.iter().find(|i| i.id == hit_id) {
                                    if let ItemKind::Note { text, color, font_size } = &it.kind {
                                        self.note_editor = Some(NoteEditor {
                                            item_id: hit_id,
                                            text: text.clone(),
                                            color: *color,
                                            font_size: *font_size,
                                        });
                                    }
                                }
                            } else if let Some(aid) = asset_id {
                                if let Some(m) = self.tabs[tab_idx].assets.get(&aid) {
                                    if m.kind == AssetKind::Video {
                                        if let Some(ref p) = m.disk_path {
                                            open_with_os(p);
                                        }
                                    }
                                }
                            }
                            self.last_click = None;
                            return;
                        }
                    }
                    self.last_click = Some((hit_id, now));

                    let tab = &mut self.tabs[tab_idx];
                    if shift {
                        if tab.selected.contains(&hit_id) {
                            tab.selected.remove(&hit_id);
                        } else {
                            tab.selected.insert(hit_id);
                        }
                    } else if !tab.selected.contains(&hit_id) {
                        tab.selected.clear();
                        if let Some(gid) = hit_gid {
                            for it in &tab.items {
                                if it.group_id == Some(gid) {
                                    tab.selected.insert(it.id);
                                }
                            }
                        } else {
                            tab.selected.insert(hit_id);
                        }
                    }

                    if !self.locked {
                        let origins = tab
                            .items
                            .iter()
                            .filter(|i| tab.selected.contains(&i.id))
                            .map(|i| (i.id, i.x, i.y))
                            .collect();
                        self.drag = Some(DragState::Move {
                            pane: pane_idx,
                            start_world: wpos,
                            origins,
                            pushed_undo: false,
                        });
                    }
                } else {
                    self.drag = Some(DragState::BoxSelect {
                        pane: pane_idx,
                        start_screen: pos,
                        cur_screen: pos,
                        additive: shift,
                    });
                }
            }
        }

        if let Some(mut ds) = self.drag.take() {
            match &mut ds {
                DragState::Pan { pane, start_screen, start_cam_x, start_cam_y } if *pane == pane_idx => {
                    if middle_down || primary_down {
                        let tab = &mut self.tabs[tab_idx];
                        let tcam = if use_mirror_cam { &mut tab.mirror_camera } else { &mut tab.camera };
                        tcam.x = *start_cam_x + (pos.x - start_screen.x);
                        tcam.y = *start_cam_y + (pos.y - start_screen.y);
                        self.drag = Some(ds);
                    }
                }
                DragState::VpDrag { item_id, vp_idx, pushed_undo } => {
                    if primary_down {
                        if !*pushed_undo {
                            self.tabs[tab_idx].push_undo();
                            *pushed_undo = true;
                        }
                        let cam = if use_mirror_cam { self.tabs[tab_idx].mirror_camera } else { self.tabs[tab_idx].camera };
                        let wpos = cam.screen_to_world(pos, origin);
                        if let Some(it) = self.tabs[tab_idx].items.iter_mut().find(|i| i.id == *item_id) {
                            if let Some(ref mut pf) = it.pf {
                                if let Some(vp) = pf.vps.get_mut(*vp_idx) {
                                    vp.u = (wpos.x - it.x) / it.w.max(1.0);
                                    vp.v = (wpos.y - it.y) / it.h.max(1.0);
                                }
                            }
                        }
                        self.drag = Some(ds);
                    }
                }
                DragState::Move { pane, start_world, origins, pushed_undo } if *pane == pane_idx => {
                    if primary_down {
                        let cam = if use_mirror_cam { self.tabs[tab_idx].mirror_camera } else { self.tabs[tab_idx].camera };
                        let wpos = cam.screen_to_world(pos, origin);
                        let dx = wpos.x - start_world.x;
                        let dy = wpos.y - start_world.y;
                        if !*pushed_undo && (dx.abs() > 1.5 || dy.abs() > 1.5) {
                            self.tabs[tab_idx].push_undo();
                            *pushed_undo = true;
                        }
                        if *pushed_undo {
                            let map: HashMap<u64, (f32, f32)> = origins.iter().map(|&(id, x, y)| (id, (x, y))).collect();
                            for it in &mut self.tabs[tab_idx].items {
                                if let Some(&(ox, oy)) = map.get(&it.id) {
                                    it.x = ox + dx;
                                    it.y = oy + dy;
                                }
                            }
                        }
                        self.drag = Some(ds);
                    }
                }
                DragState::Scale { pane, bounds, origins, pushed_undo } if *pane == pane_idx => {
                    if primary_down {
                        if !*pushed_undo {
                            self.tabs[tab_idx].push_undo();
                            *pushed_undo = true;
                        }
                        let cam = if use_mirror_cam { self.tabs[tab_idx].mirror_camera } else { self.tabs[tab_idx].camera };
                        let wpos = cam.screen_to_world(pos, origin);
                        let s = ((wpos.x - bounds.min.x) / bounds.width().max(1.0)).max(0.04);
                        let map: HashMap<u64, (f32, f32, f32, f32, Option<f32>)> =
                            origins.iter().map(|&(id, x, y, w, h, fs)| (id, (x, y, w, h, fs))).collect();
                        for it in &mut self.tabs[tab_idx].items {
                            if let Some(&(ox, oy, ow, oh, ofs)) = map.get(&it.id) {
                                it.x = bounds.min.x + (ox - bounds.min.x) * s;
                                it.y = bounds.min.y + (oy - bounds.min.y) * s;
                                it.w = ow * s;
                                it.h = oh * s;
                                if let (Some(fs0), ItemKind::Note { font_size, .. }) = (ofs, &mut it.kind) {
                                    *font_size = (fs0 * s).clamp(8.0, 300.0);
                                }
                            }
                        }
                        self.drag = Some(ds);
                    }
                }
                DragState::BoxSelect { pane, start_screen, cur_screen, additive } if *pane == pane_idx => {
                    *cur_screen = pos;
                    if primary_released {
                        let cam = if use_mirror_cam { self.tabs[tab_idx].mirror_camera } else { self.tabs[tab_idx].camera };
                        let br = Rect::from_two_pos(*start_screen, *cur_screen);
                        if br.width() < 4.0 && br.height() < 4.0 {
                            if !*additive {
                                self.tabs[tab_idx].selected.clear();
                            }
                        } else {
                            let wr = Rect::from_two_pos(
                                cam.screen_to_world(br.min, origin),
                                cam.screen_to_world(br.max, origin),
                            );
                            let tab = &mut self.tabs[tab_idx];
                            if !*additive {
                                tab.selected.clear();
                            }
                            for it in &tab.items {
                                if it.world_rect().intersects(wr) {
                                    tab.selected.insert(it.id);
                                }
                            }
                        }
                    } else if primary_down {
                        self.drag = Some(ds);
                    }
                }
                _ => {
                    self.drag = Some(ds);
                }
            }
        }
    }

    fn draw_overlays(&mut self, ctx: &Context) {
        // Color Palette floating panel
        self.refresh_palette_if_needed();
        if self.pal.open {
            let mut open = self.pal.open;
            let mut copy_hex: Option<String> = None;
            let mut recount = false;
            egui::Window::new("Palet Warna")
                .open(&mut open)
                .default_width(236.0)
                .resizable(false)
                .show(ctx, |ui| {
                    if self.pal.swatches.is_empty() {
                        ui.label("Pilih minimal 1 gambar untuk melihat palet warna.");
                    } else {
                        ui.horizontal(|ui| {
                            ui.label(format!("{} warna · {} gambar", self.pal.swatches.len(), self.pal.img_count));
                            if ui.small_button("Salin Semua").clicked() {
                                let all: Vec<&str> = self.pal.swatches.iter().map(|s| s.hex.as_str()).collect();
                                copy_hex = Some(all.join(", "));
                            }
                        });
                        ui.horizontal(|ui| {
                            for n in [6usize, 8, 12, 16] {
                                if ui.selectable_label(self.cfg.pal_count == n, format!("{}", n)).clicked() {
                                    self.cfg.pal_count = n;
                                    self.persist_cfg();
                                    recount = true;
                                }
                            }
                            if ui.checkbox(&mut self.cfg.pal_ignore_bg, "Tanpa BG").changed() {
                                self.persist_cfg();
                                recount = true;
                            }
                        });
                        ui.separator();
                        egui::ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                            for sw in &self.pal.swatches {
                                ui.horizontal(|ui| {
                                    let (r, _) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::hover());
                                    ui.painter().rect_filled(r, 4.0, Color32::from_rgb(sw.rgb[0], sw.rgb[1], sw.rgb[2]));
                                    if ui.button(&sw.hex).clicked() {
                                        copy_hex = Some(sw.hex.clone());
                                    }
                                    ui.label(format!("{}%", sw.pct));
                                });
                            }
                        });
                    }
                });
            self.pal.open = open;
            if recount {
                self.pal.last_sig = 0;
            }
            if let Some(txt) = copy_hex {
                if let Ok(mut cb) = Clipboard::new() {
                    let _ = cb.set_text(txt.clone());
                }
                self.toast(format!("Disalin: {}", txt), 1.6);
            }
        }

        // Perspective floating controls when a single image with pf is selected
        if self.active().selected.len() == 1 && !self.locked && self.ss.is_none() {
            let sid = *self.active().selected.iter().next().unwrap();
            let has_pf = self.active().items.iter().find(|i| i.id == sid).and_then(|i| i.pf.as_ref()).is_some();
            if has_pf {
                let mut set_mode: Option<u8> = None;
                let mut do_reset = false;
                egui::Area::new(egui::Id::new("pf_bar"))
                    .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -34.0))
                    .show(ctx, |ui| {
                        egui::Frame::new()
                            .fill(Color32::from_rgba_unmultiplied(24, 26, 32, 240))
                            .stroke(Stroke::new(1.0, Color32::from_white_alpha(26)))
                            .corner_radius(10.0)
                            .inner_margin(egui::Margin::symmetric(10, 6))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    if let Some(it) = self.active_mut().items.iter_mut().find(|i| i.id == sid) {
                                        if let Some(ref mut pf) = it.pf {
                                            for m in 1u8..=4 {
                                                if ui.selectable_label(pf.mode == m, format!("{}T", m)).clicked() {
                                                    set_mode = Some(m);
                                                }
                                            }
                                            ui.separator();
                                            ui.add(egui::Slider::new(&mut pf.rays, 6..=36).text("Garis"));
                                            ui.add(egui::Slider::new(&mut pf.opacity, 0.15..=1.0).text("Opasitas"));
                                            ui.checkbox(&mut pf.locked, "Kunci");
                                            if ui.button("Reset").clicked() {
                                                do_reset = true;
                                            }
                                            if ui.button("Hapus").clicked() {
                                                set_mode = Some(0);
                                            }
                                        }
                                    }
                                });
                            });
                    });
                if do_reset {
                    if let Some(it) = self.active_mut().items.iter_mut().find(|i| i.id == sid) {
                        if let Some(ref mut pf) = it.pf {
                            let m = pf.mode;
                            pf.vps = PerspectiveGuide::default_for(m).vps;
                        }
                    }
                } else if let Some(m) = set_mode {
                    self.set_perspective_selected(m);
                }
            }
        }

        // Quick search (Ctrl+K)
        if self.search_open {
            let mut jump_item: Option<u64> = None;
            let mut jump_group: Option<u64> = None;
            let mut open = self.search_open;
            egui::Window::new("Cari Cepat (Ctrl+K)")
                .open(&mut open)
                .collapsible(false)
                .default_width(360.0)
                .anchor(Align2::CENTER_TOP, vec2(0.0, 56.0))
                .show(ctx, |ui| {
                    let resp = ui.add(
                        egui::TextEdit::singleline(&mut self.search_query)
                            .desired_width(f32::INFINITY)
                            .hint_text("Nama file, teks catatan, atau nama grup…"),
                    );
                    resp.request_focus();
                    let kw = self.search_query.trim().to_lowercase();
                    ui.separator();
                    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        let tab = self.active();
                        for (gid, g) in &tab.groups {
                            if kw.is_empty() || g.name.to_lowercase().contains(&kw) {
                                if ui.button(format!("[Grup] {}", g.name)).clicked() {
                                    jump_group = Some(*gid);
                                }
                            }
                        }
                        for it in &tab.items {
                            match &it.kind {
                                ItemKind::Note { text, .. } => {
                                    let lbl = if text.is_empty() { "Catatan kosong" } else { text.as_str() };
                                    if kw.is_empty() || lbl.to_lowercase().contains(&kw) {
                                        if ui.button(format!("[Catatan] {}", lbl.chars().take(42).collect::<String>())).clicked() {
                                            jump_item = Some(it.id);
                                        }
                                    }
                                }
                                ItemKind::Media { asset_id } => {
                                    if let Some(m) = tab.assets.get(asset_id) {
                                        if kw.is_empty() || m.name.to_lowercase().contains(&kw) {
                                            let tag = if m.kind == AssetKind::Video { "Video" } else { "Gambar" };
                                            if ui.button(format!("[{}] {}", tag, m.name)).clicked() {
                                                jump_item = Some(it.id);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    });
                });
            self.search_open = open;
            if let Some(id) = jump_item {
                self.active_mut().selected.clear();
                self.active_mut().selected.insert(id);
                self.fit_to_item(id, 2.0);
                self.search_open = false;
            } else if let Some(gid) = jump_group {
                let ids: HashSet<u64> = self.active().items.iter().filter(|i| i.group_id == Some(gid)).map(|i| i.id).collect();
                let vp = self.last_pane_size;
                let tab = self.active_mut();
                tab.selected = ids;
                let b = tab.selection_bounds();
                tab.fit_rect(b, vp, 2.0);
                self.search_open = false;
            }
        }

        // Tidy live preview window
        if let Some(mut t) = self.tidy.take() {
            let mut apply = false;
            let mut cancel = false;
            let mut changed = false;
            egui::Window::new("Tata Ulang (Tidy)")
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        changed |= ui.selectable_value(&mut t.mode, TidyMode::Rows, "Baris").changed();
                        changed |= ui.selectable_value(&mut t.mode, TidyMode::Justified, "Rata Baris").changed();
                        changed |= ui.selectable_value(&mut t.mode, TidyMode::Columns, "Kolom").changed();
                    });
                    egui::ComboBox::from_label("Urutan")
                        .selected_text(t.order.label())
                        .show_ui(ui, |ui| {
                            for o in [
                                TidyOrder::Position,
                                TidyOrder::Inserted,
                                TidyOrder::Name,
                                TidyOrder::Luminance,
                                TidyOrder::Hue,
                                TidyOrder::Random,
                            ] {
                                changed |= ui.selectable_value(&mut t.order, o, o.label()).changed();
                            }
                        });
                    changed |= ui.add(egui::Slider::new(&mut t.gap, 0.0..=48.0).text("Jarak (px)")).changed();
                    changed |= ui.add(egui::Slider::new(&mut t.width_mult, 0.4..=2.5).text("Lebar")).changed();
                    ui.horizontal(|ui| {
                        if ui.button("Batal").clicked() { cancel = true; }
                        if ui.button("Terapkan").clicked() { apply = true; }
                    });
                });
            if changed {
                self.active_mut().items = t.backup_items.clone();
                apply_tidy_layout(self.active_mut(), t.mode, t.order, t.gap, t.width_mult);
            }
            if cancel {
                self.active_mut().items = t.backup_items;
            } else if apply {
                let b = t.backup_items;
                let cur = self.active().items.clone();
                self.active_mut().items = b;
                self.active_mut().push_undo();
                self.active_mut().items = cur;
                self.toast("Susunan diterapkan", 1.2);
            } else {
                self.tidy = Some(t);
            }
        }

        // Duplicate Finder window
        if let Some(mut dp) = self.dup.take() {
            if let Some(ref rx) = dp.rx {
                if let Ok(res) = rx.try_recv() {
                    dp.scanning = false;
                    self.active_mut().selected = res.extra_item_ids.iter().copied().collect();
                    dp.result = Some(res);
                    dp.rx = None;
                }
            }
            let mut keep_open = true;
            let mut rescan = false;
            let mut do_see = false;
            let mut do_del = false;
            egui::Window::new("Cari Gambar Duplikat")
                .open(&mut keep_open)
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        rescan |= ui.selectable_value(&mut dp.mode, DupMode::Exact, "Persis sama").changed();
                        rescan |= ui.selectable_value(&mut dp.mode, DupMode::Similar, "Mirip (dHash)").changed();
                    });
                    ui.horizontal(|ui| {
                        ui.label("Simpan:");
                        rescan |= ui.selectable_value(&mut dp.keep, DupKeep::BestRes, "Resolusi terbesar").changed();
                        rescan |= ui.selectable_value(&mut dp.keep, DupKeep::First, "Awal").changed();
                        rescan |= ui.selectable_value(&mut dp.keep, DupKeep::Last, "Akhir").changed();
                    });
                    if dp.mode == DupMode::Similar {
                        ui.horizontal(|ui| {
                            ui.label("Kemiripan:");
                            rescan |= ui.selectable_value(&mut dp.threshold, 3, "Ketat").changed();
                            rescan |= ui.selectable_value(&mut dp.threshold, 6, "Sedang").changed();
                            rescan |= ui.selectable_value(&mut dp.threshold, 10, "Longgar").changed();
                        });
                    }
                    rescan |= ui.checkbox(&mut dp.only_selection, "Hanya dari pilihan").changed();
                    ui.separator();
                    if dp.scanning {
                        ui.label("Memindai gambar secara paralel…");
                        ctx.request_repaint_after(Duration::from_millis(50));
                    } else if let Some(ref r) = dp.result {
                        if r.extra_item_ids.is_empty() {
                            ui.label("Tidak ada duplikat ditemukan.");
                        } else {
                            ui.label(format!("{} set duplikat, {} salinan berlebih dipilih.", r.sets, r.extra_item_ids.len()));
                            ui.horizontal(|ui| {
                                if ui.button("Lihat").clicked() { do_see = true; }
                                if ui.button("Hapus Duplikat").clicked() { do_del = true; }
                            });
                        }
                    }
                });
            if keep_open {
                self.dup = Some(dp);
                if rescan {
                    self.start_dup_scan();
                } else if do_see {
                    let vp = self.last_pane_size;
                    let b = self.active().selection_bounds();
                    self.active_mut().fit_rect(b, vp, 2.0);
                } else if do_del {
                    self.delete_selected();
                    self.dup = None;
                    self.toast("Duplikat dihapus (Ctrl+Z untuk batal)", 2.8);
                }
            }
        }

        // Video thumbnail picker (portable ffmpeg)
        if let Some(mut ve) = self.vthumb_editor.take() {
            let mut keep = true;
            let mut apply = false;
            let has_ff = find_ffmpeg().is_some();
            egui::Window::new("Pilih Frame Thumbnail Video")
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    if !has_ff {
                        ui.label("Letakkan ffmpeg.exe di samping RefDesk (atau di PATH) untuk membuat thumbnail video otomatis.");
                    } else {
                        ui.add(egui::Slider::new(&mut ve.sec, 0.0..=600.0).text("Detik ke-"));
                    }
                    ui.horizontal(|ui| {
                        if has_ff && ui.button("Ambil Frame").clicked() {
                            apply = true;
                            keep = false;
                        }
                        if ui.button("Tutup").clicked() {
                            keep = false;
                        }
                    });
                });
            if apply {
                if let Some(m) = self.active_mut().assets.get_mut(&ve.asset_id) {
                    m.video_thumb_sec = ve.sec;
                    m.thumb_path = None;
                }
                self.cache.invalidate_asset(ve.asset_id);
                self.toast("Thumbnail video diperbarui", 1.5);
            }
            if keep {
                self.vthumb_editor = Some(ve);
            }
        }

        // Note editor
        if let Some(mut ed) = self.note_editor.take() {
            let mut keep = true;
            let mut apply = false;
            egui::Window::new("Edit Catatan")
                .collapsible(false)
                .resizable(true)
                .default_width(300.0)
                .show(ctx, |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut ed.text)
                            .desired_rows(5)
                            .desired_width(f32::INFINITY)
                            .hint_text("Tulis catatan…"),
                    );
                    ui.add(egui::Slider::new(&mut ed.font_size, 10.0..=72.0).text("Ukuran font"));
                    ui.horizontal(|ui| {
                        for c in NOTE_COLORS {
                            let col = Color32::from_rgb(c[0], c[1], c[2]);
                            let (r, resp) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
                            ui.painter().rect_filled(r, 10.0, col);
                            if ed.color == c {
                                ui.painter().rect_stroke(r, 10.0, Stroke::new(2.0, Color32::from_rgb(143, 164, 255)), StrokeKind::Outside);
                            }
                            if resp.clicked() { ed.color = c; }
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.button("Simpan").clicked() { apply = true; keep = false; }
                        if ui.button("Tutup").clicked() { keep = false; }
                    });
                });
            if apply {
                let tab = self.active_mut();
                tab.push_undo();
                if let Some(it) = tab.items.iter_mut().find(|i| i.id == ed.item_id) {
                    it.kind = ItemKind::Note { text: ed.text.clone(), color: ed.color, font_size: ed.font_size };
                }
            }
            if keep { self.note_editor = Some(ed); }
        }

        // Group editor
        if let Some(mut ed) = self.group_editor.take() {
            let mut keep = true;
            let mut apply = false;
            egui::Window::new("Edit Grup")
                .collapsible(false)
                .resizable(false)
                .show(ctx, |ui| {
                    ui.text_edit_singleline(&mut ed.name);
                    ui.horizontal(|ui| {
                        for c in GROUP_COLORS.iter().take(8) {
                            let col = Color32::from_rgb(c[0], c[1], c[2]);
                            let (r, resp) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
                            ui.painter().rect_filled(r, 10.0, col);
                            if ed.color == *c {
                                ui.painter().rect_stroke(r, 10.0, Stroke::new(2.0, Color32::from_rgb(143, 164, 255)), StrokeKind::Outside);
                            }
                            if resp.clicked() { ed.color = *c; }
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.button("OK").clicked() { apply = true; keep = false; }
                        if ui.button("Tutup").clicked() { keep = false; }
                    });
                });
            if apply {
                if let Some(g) = self.active_mut().groups.get_mut(&ed.group_id) {
                    g.name = ed.name.trim().to_string();
                    g.color = ed.color;
                }
            }
            if keep { self.group_editor = Some(ed); }
        }

        // Slideshow overlay & controls
        if self.ss.is_some() {
            let mut step = 0isize;
            let mut stop = false;
            let mut toggle_pause = false;
            let mut toggle_mode = false;
            let mut toggle_rand = false;
            let (cur_id, idx, total, mode, paused, random, mut dur, prog) = {
                let ss = self.ss.as_mut().unwrap();
                let now = Instant::now();
                let dt = now.duration_since(ss.last_tick).as_secs_f32();
                ss.last_tick = now;
                if !ss.paused {
                    ss.elapsed += dt;
                    if ss.elapsed >= ss.duration_sec {
                        step = 1;
                    }
                }
                (
                    ss.ids[ss.idx],
                    ss.idx,
                    ss.ids.len(),
                    ss.mode,
                    ss.paused,
                    ss.random,
                    ss.duration_sec,
                    (ss.elapsed / ss.duration_sec.max(0.1)).clamp(0.0, 1.0),
                )
            };

            if mode == SlideshowMode::Focus {
                egui::Area::new(egui::Id::new("ss_focus"))
                    .fixed_pos(Pos2::ZERO)
                    .show(ctx, |ui| {
                        let screen = ctx.screen_rect();
                        let painter = ui.painter();
                        painter.rect_filled(screen, 0.0, Color32::from_rgb(13, 15, 19));
                        let tab = &self.tabs[self.active_tab];
                        if let Some(it) = tab.items.iter().find(|i| i.id == cur_id) {
                            if let Some(aid) = it.asset_id() {
                                if let Some(meta) = tab.assets.get(&aid) {
                                    if let Some(tid) = self.cache.get_or_request(meta, Tier::High, self.filter) {
                                        let vw = (screen.width() - 40.0).max(80.0);
                                        let vh = (screen.height() - 90.0).max(80.0);
                                        let sc = (vw / it.w.max(1.0)).min(vh / it.h.max(1.0));
                                        let size = vec2(it.w * sc, it.h * sc);
                                        let r = Rect::from_center_size(screen.center() - vec2(0.0, 16.0), size);
                                        draw_transformed_image(painter, tid, r, it.rot_deg, it.flip_h, it.flip_v);
                                    }
                                }
                            }
                        }
                    });
            }

            egui::Area::new(egui::Id::new("ss_bar"))
                .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -34.0))
                .show(ctx, |ui| {
                    egui::Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(24, 26, 32, 235))
                        .stroke(Stroke::new(1.0, Color32::from_white_alpha(26)))
                        .corner_radius(10.0)
                        .inner_margin(egui::Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                if ui.button("◀").clicked() { step = -1; }
                                if ui.button(if paused { "▶" } else { "⏸" }).clicked() { toggle_pause = true; }
                                if ui.button("▶").clicked() { step = 1; }
                                if ui.button(if mode == SlideshowMode::Canvas { "Kanvas" } else { "Fokus" }).clicked() { toggle_mode = true; }
                                if ui.selectable_label(random, if random { "Acak" } else { "Urut" }).clicked() { toggle_rand = true; }
                                ui.add(egui::DragValue::new(&mut dur).range(1.0..=300.0).suffix(" dtk"));
                                ui.label(format!("{}/{}", idx + 1, total));
                                if ui.button("⏹").clicked() { stop = true; }
                            });
                            let (pr, _) = ui.allocate_exact_size(vec2(ui.available_width().max(120.0), 3.0), Sense::hover());
                            ui.painter().rect_filled(pr, 2.0, Color32::from_white_alpha(24));
                            let fill = Rect::from_min_size(pr.min, vec2(pr.width() * prog, pr.height()));
                            ui.painter().rect_filled(fill, 2.0, Color32::from_rgb(143, 164, 255));
                        });
                });

            if let Some(ref mut ss) = self.ss {
                ss.duration_sec = dur;
                if toggle_pause { ss.paused = !ss.paused; }
                if toggle_mode {
                    ss.mode = if ss.mode == SlideshowMode::Canvas { SlideshowMode::Focus } else { SlideshowMode::Canvas };
                    self.cfg.ss_focus_mode = ss.mode == SlideshowMode::Focus;
                    self.persist_cfg();
                }
                if toggle_rand {
                    ss.random = !ss.random;
                    self.cfg.ss_random = ss.random;
                    self.persist_cfg();
                    if ss.random { shuffle_ids(&mut ss.ids); }
                }
                self.cfg.ss_duration_sec = dur;
            }
            if stop {
                self.stop_slideshow();
            } else if step != 0 {
                self.step_slideshow(step);
            }
            ctx.request_repaint_after(Duration::from_millis(33));
        }

        // Toast overlay
        if let Some((ref msg, until)) = self.toast {
            if Instant::now() < until {
                egui::Area::new(egui::Id::new("toast"))
                    .anchor(Align2::CENTER_TOP, vec2(0.0, 42.0))
                    .show(ctx, |ui| {
                        egui::Frame::new()
                            .fill(Color32::from_rgba_unmultiplied(24, 26, 32, 238))
                            .stroke(Stroke::new(1.0, Color32::from_white_alpha(26)))
                            .corner_radius(10.0)
                            .inner_margin(egui::Margin::symmetric(14, 7))
                            .show(ui, |ui| {
                                ui.label(egui::RichText::new(msg).color(Color32::WHITE));
                            });
                    });
                ctx.request_repaint_after(Duration::from_millis(120));
            } else {
                self.toast = None;
            }
        }
    }
}

impl eframe::App for RefDeskApp {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.cache.begin_frame();
        let uploaded = self.cache.poll_uploads(ctx, self.filter);

        self.handle_shortcuts(ctx);
        self.handle_dropped_files(ctx);

        self.draw_tab_bar(ctx);
        self.draw_status_bar(ctx);
        self.draw_main_area(ctx);
        self.draw_overlays(ctx);

        if uploaded || self.cache.in_flight_count() > 0 {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
    }
}

fn draw_transformed_image(
    painter: &egui::Painter,
    tex_id: egui::TextureId,
    rect: Rect,
    rot_deg: i32,
    flip_h: bool,
    flip_v: bool,
) {
    let r = ((rot_deg % 360) + 360) % 360;
    if r == 0 && !flip_h && !flip_v {
        painter.image(
            tex_id,
            rect,
            Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
            Color32::WHITE,
        );
        return;
    }

    let u0 = if flip_h { 1.0 } else { 0.0 };
    let u1 = if flip_h { 0.0 } else { 1.0 };
    let v0 = if flip_v { 1.0 } else { 0.0 };
    let v1 = if flip_v { 0.0 } else { 1.0 };

    let c = rect.center();
    let swapped = r == 90 || r == 270;
    let hw = (if swapped { rect.height() } else { rect.width() }) * 0.5;
    let hh = (if swapped { rect.width() } else { rect.height() }) * 0.5;
    let rad = (r as f32).to_radians();
    let (sn, cs) = rad.sin_cos();
    let rot = |dx: f32, dy: f32| pos2(c.x + dx * cs - dy * sn, c.y + dx * sn + dy * cs);

    let mut mesh = Mesh::with_texture(tex_id);
    mesh.vertices.push(egui::epaint::Vertex { pos: rot(-hw, -hh), uv: pos2(u0, v0), color: Color32::WHITE });
    mesh.vertices.push(egui::epaint::Vertex { pos: rot(hw, -hh), uv: pos2(u1, v0), color: Color32::WHITE });
    mesh.vertices.push(egui::epaint::Vertex { pos: rot(hw, hh), uv: pos2(u1, v1), color: Color32::WHITE });
    mesh.vertices.push(egui::epaint::Vertex { pos: rot(-hw, hh), uv: pos2(u0, v1), color: Color32::WHITE });
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(Shape::mesh(mesh));
}

fn shuffle_ids(ids: &mut [u64]) {
    let mut seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64 ^ d.as_secs())
        .unwrap_or(98765);
    for i in (1..ids.len()).rev() {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let j = (seed as usize) % (i + 1);
        ids.swap(i, j);
    }
}
