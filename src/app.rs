use crate::cache::{is_supported_image, read_image_dimensions, TextureCache, Tier};
use crate::model::{
    ink_color, is_light, CanvasItem, GroupInfo, ItemKind, Tab, TidyMode, BG_PRESETS, GROUP_COLORS,
    NOTE_COLORS,
};
use crate::storage::{load_rdesk, save_rdesk};
use egui::{
    pos2, vec2, Align2, Color32, Context, FontId, Key, Mesh, Pos2, Rect, Sense, Shape, Stroke,
    StrokeKind, Vec2, WindowLevel,
};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use walkdir::WalkDir;

const DEFAULT_CACHE_MB: usize = 384;
const ITEM_GAP: f32 = 8.0;
const GROUP_PAD: f32 = 22.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    Select,
    Pan,
}

enum DragState {
    Pan {
        start_screen: Pos2,
        start_cam_x: f32,
        start_cam_y: f32,
    },
    Move {
        start_world: Pos2,
        origins: Vec<(u64, f32, f32)>,
        pushed_undo: bool,
    },
    Scale {
        bounds: Rect,
        origins: Vec<(u64, f32, f32, f32, f32, Option<f32>)>,
        pushed_undo: bool,
    },
    BoxSelect {
        start_screen: Pos2,
        cur_screen: Pos2,
        additive: bool,
    },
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

pub struct RefDeskApp {
    tabs: Vec<Tab>,
    active_tab: usize,
    tab_seq: usize,
    next_id: u64,
    cache: TextureCache,
    tool: Tool,
    locked: bool,
    pinned: bool,
    show_grid: bool,
    bg_color: [u8; 3],
    drag: Option<DragState>,
    space_held: bool,
    toast: Option<(String, Instant)>,
    note_editor: Option<NoteEditor>,
    group_editor: Option<GroupEditor>,
    tidy_open: bool,
    tidy_mode: TidyMode,
    tidy_gap: f32,
    rename_tab_idx: Option<usize>,
    rename_tab_buf: String,
    last_click: Option<(u64, Instant)>,
    last_canvas_size: Vec2,
}

impl RefDeskApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = Color32::from_rgb(18, 19, 22);
        visuals.window_fill = Color32::from_rgb(24, 26, 32);
        cc.egui_ctx.set_visuals(visuals);

        Self {
            tabs: vec![Tab::new("Papan 1".to_string())],
            active_tab: 0,
            tab_seq: 1,
            next_id: 1,
            cache: TextureCache::new(DEFAULT_CACHE_MB),
            tool: Tool::Select,
            locked: false,
            pinned: false,
            show_grid: true,
            bg_color: BG_PRESETS[0],
            drag: None,
            space_held: false,
            toast: None,
            note_editor: None,
            group_editor: None,
            tidy_open: false,
            tidy_mode: TidyMode::Justified,
            tidy_gap: 8.0,
            rename_tab_idx: None,
            rename_tab_buf: String::new(),
            last_click: None,
            last_canvas_size: vec2(1280.0, 720.0),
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

    fn add_tab(&mut self) {
        self.tab_seq += 1;
        let tab = Tab::new(format!("Papan {}", self.tab_seq));
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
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

    /// Reads ONLY image headers in parallel via `rayon` (zero pixel decode).
    /// Importing 5,000 images takes < 1 second and uses ~2 MB RAM.
    fn import_paths(&mut self, paths: Vec<PathBuf>, at_world: Option<Pos2>) {
        if self.locked {
            self.toast("Kanvas terkunci, buka dulu", 2.0);
            return;
        }

        // Check if any dropped path is a .rdesk archive
        for p in &paths {
            if p.extension()
                .and_then(|s| s.to_str())
                .map(|s| s.eq_ignore_ascii_case("rdesk"))
                .unwrap_or(false)
            {
                self.open_rdesk_path(p);
                return;
            }
        }

        let mut img_files = Vec::new();
        for p in paths {
            if p.is_dir() {
                for entry in WalkDir::new(&p).into_iter().filter_map(|e| e.ok()) {
                    let ep = entry.path();
                    if ep.is_file() && is_supported_image(ep) {
                        img_files.push(ep.to_path_buf());
                    }
                }
            } else if p.is_file() && is_supported_image(&p) {
                img_files.push(p);
            }
        }

        if img_files.is_empty() {
            self.toast("Tidak ada file gambar didukung", 2.0);
            return;
        }

        let dims: Vec<(PathBuf, Option<(u32, u32)>)> = img_files
            .into_par_iter()
            .map(|p| {
                let d = read_image_dimensions(&p);
                (p, d)
            })
            .collect();

        let valid: Vec<(PathBuf, u32, u32)> = dims
            .into_iter()
            .filter_map(|(p, d)| d.map(|(w, h)| (p, w.max(1), h.max(1))))
            .collect();

        if valid.is_empty() {
            self.toast("Gagal membaca header gambar", 2.5);
            return;
        }

        let first_import = self.active().items.is_empty();
        let center = at_world.unwrap_or_else(|| {
            let cam = self.active().camera;
            cam.screen_to_world(
                pos2(self.last_canvas_size.x * 0.5, self.last_canvas_size.y * 0.5),
                Pos2::ZERO,
            )
        });

        let count = valid.len();
        let cols = (count as f32).sqrt().ceil().max(1.0) as usize;

        // Precompute average display tile size for centering
        let avg_size = valid
            .iter()
            .map(|(_, w, h)| {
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

        for (path, w, h) in valid {
            let asset_id = self.alloc_id();
            let item_id = self.alloc_id();
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("image")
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
                crate::model::AssetMeta {
                    id: asset_id,
                    name,
                    width: w,
                    height: h,
                    disk_path: Some(path),
                    archive_path: None,
                    archive_entry: None,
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
                kind: ItemKind::Image { asset_id },
            });
            new_ids.push(item_id);
            x += dw + ITEM_GAP;
            row_h = row_h.max(dh);
            col += 1;
        }

        let vp = self.last_canvas_size;
        let tab = self.active_mut();
        tab.selected = new_ids.into_iter().collect();
        if first_import {
            let b = tab.all_bounds();
            tab.fit_rect(b, vp, 1.5);
        }
        self.toast(format!("{} gambar dimuat (disk-backed)", count), 2.5);
    }

    fn open_files_dialog(&mut self) {
        if let Some(files) = rfd::FileDialog::new()
            .add_filter(
                "Gambar",
                &["png", "jpg", "jpeg", "webp", "gif", "bmp", "tif", "tiff"],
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

    fn open_rdesk_dialog(&mut self) {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("RefDesk Board", &["rdesk"])
            .pick_file()
        {
            self.open_rdesk_path(&path);
        }
    }

    fn open_rdesk_path(&mut self, path: &Path) {
        match load_rdesk(path) {
            Ok(mut tab) => {
                // Advance next_id past all loaded IDs to avoid collisions
                let max_item = tab.items.iter().map(|i| i.id).max().unwrap_or(0);
                let max_asset = tab.assets.keys().copied().max().unwrap_or(0);
                let max_group = tab.groups.keys().copied().max().unwrap_or(0);
                self.next_id = self
                    .next_id
                    .max(max_item.max(max_asset).max(max_group).saturating_add(1));

                let count = tab.items.len();
                let vp = self.last_canvas_size;
                if tab.camera.zoom <= 0.0 {
                    let b = tab.all_bounds();
                    tab.fit_rect(b, vp, 1.5);
                }
                if self.active().items.is_empty() && !self.active().dirty {
                    self.tabs[self.active_tab] = tab;
                } else {
                    self.tabs.push(tab);
                    self.active_tab = self.tabs.len() - 1;
                }
                self.toast(format!("{} item dimuat dari .rdesk", count), 2.5);
            }
            Err(e) => {
                self.toast(format!("Gagal buka .rdesk: {}", e), 4.0);
            }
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

    fn add_note(&mut self, at_world: Option<Pos2>) {
        if self.locked {
            self.toast("Kanvas terkunci", 1.8);
            return;
        }
        let id = self.alloc_id();
        let cam = self.active().camera;
        let center = at_world.unwrap_or_else(|| {
            cam.screen_to_world(
                pos2(self.last_canvas_size.x * 0.5, self.last_canvas_size.y * 0.5),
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
        for it in &mut tab.items {
            if tab.selected.contains(&it.id) && !it.is_note() {
                let cx = it.x + it.w * 0.5;
                let cy = it.y + it.h * 0.5;
                it.rot_deg = ((it.rot_deg + delta_deg) % 360 + 360) % 360;
                std::mem::swap(&mut it.w, &mut it.h);
                it.x = cx - it.w * 0.5;
                it.y = cy - it.h * 0.5;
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
        let color = GROUP_COLORS[tab.next_group_color % GROUP_COLORS.len()];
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

    fn apply_tidy(&mut self) {
        if self.locked {
            return;
        }
        let tab = self.active_mut();
        let indices: Vec<usize> = if tab.selected.len() >= 2 {
            tab.items
                .iter()
                .enumerate()
                .filter(|(_, i)| tab.selected.contains(&i.id))
                .map(|(k, _)| k)
                .collect()
        } else {
            (0..tab.items.len()).collect()
        };
        if indices.len() < 2 {
            return;
        }

        tab.push_undo();
        let gap = self.tidy_gap;

        let mut origin_x = f32::MAX;
        let mut origin_y = f32::MAX;
        let mut total_area = 0.0f32;
        let mut heights = Vec::with_capacity(indices.len());
        let mut widths = Vec::with_capacity(indices.len());
        for &idx in &indices {
            let it = &tab.items[idx];
            origin_x = origin_x.min(it.x);
            origin_y = origin_y.min(it.y);
            total_area += it.w * it.h;
            heights.push(it.h);
            widths.push(it.w);
        }
        heights.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        widths.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let med_h = heights[heights.len() / 2].max(40.0);
        let med_w = widths[widths.len() / 2].max(40.0);
        let target_w = (total_area * 1.45).sqrt().max(240.0);

        match self.tidy_mode {
            TidyMode::Rows => {
                let mut x = origin_x;
                let mut y = origin_y;
                let mut rh = 0.0f32;
                for &idx in &indices {
                    let it = &mut tab.items[idx];
                    if x > origin_x && x - origin_x + it.w > target_w {
                        x = origin_x;
                        y += rh + gap;
                        rh = 0.0;
                    }
                    it.x = x;
                    it.y = y;
                    x += it.w + gap;
                    rh = rh.max(it.h);
                }
            }
            TidyMode::Justified => {
                let mut row: Vec<(usize, f32)> = Vec::new();
                let mut sum_ar = 0.0f32;
                let mut y = origin_y;
                let flush = |tab: &mut Tab, row: &mut Vec<(usize, f32)>, sum_ar: f32, y: &mut f32, last: bool| {
                    if row.is_empty() {
                        return;
                    }
                    let mut h = (target_w - gap * (row.len() as f32 - 1.0)) / sum_ar.max(0.01);
                    if last {
                        h = h.min(med_h * 1.15);
                    }
                    let mut x = origin_x;
                    for (idx, ar) in row.drain(..) {
                        let it = &mut tab.items[idx];
                        let w = ar * h;
                        it.x = x;
                        it.y = *y;
                        it.w = w;
                        it.h = h;
                        x += w + gap;
                    }
                    *y += h + gap;
                };
                for &idx in &indices {
                    let ar = tab.items[idx].w / tab.items[idx].h.max(1.0);
                    row.push((idx, ar));
                    sum_ar += ar;
                    if sum_ar * med_h + gap * (row.len() as f32 - 1.0) >= target_w {
                        flush(tab, &mut row, sum_ar, &mut y, false);
                        sum_ar = 0.0;
                    }
                }
                flush(tab, &mut row, sum_ar, &mut y, true);
            }
            TidyMode::Columns => {
                let n = (((target_w + gap) / (med_w + gap)).round() as usize).max(1);
                let col_w = (target_w - gap * (n as f32 - 1.0)) / n as f32;
                let mut col_h = vec![0.0f32; n];
                for &idx in &indices {
                    let (best_c, _) = col_h
                        .iter()
                        .enumerate()
                        .min_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
                        .unwrap();
                    let it = &mut tab.items[idx];
                    let ar = it.w / it.h.max(1.0);
                    let h = col_w / ar.max(0.05);
                    it.x = origin_x + best_c as f32 * (col_w + gap);
                    it.y = origin_y + col_h[best_c];
                    it.w = col_w;
                    it.h = h;
                    col_h[best_c] += h + gap;
                }
            }
        }
        self.toast("Susunan dirapikan", 1.2);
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
                    i.key_pressed(Key::D),
                    i.key_pressed(Key::G),
                    i.key_pressed(Key::S),
                    i.key_pressed(Key::O),
                    i.key_pressed(Key::T),
                    i.key_pressed(Key::W),
                    i.key_pressed(Key::F),
                    i.key_pressed(Key::L),
                    i.key_pressed(Key::R),
                    i.key_pressed(Key::H),
                    i.key_pressed(Key::V),
                    i.key_pressed(Key::Delete) || i.key_pressed(Key::Backspace),
                ),
            )
        });
        let (kz, ky, ka, kd, kg, ks, ko, kt, kw, kf, kl, kr, kh, kv, kdel) = keys;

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
        } else if ctrl && kd {
            self.duplicate_selected();
        } else if ctrl && kg {
            self.group_selected();
        } else if ctrl && ks {
            self.save_rdesk_dialog(shift);
        } else if ctrl && ko {
            self.open_rdesk_dialog();
        } else if ctrl && kt {
            self.add_tab();
        } else if ctrl && kw {
            let idx = self.active_tab;
            self.close_tab(idx);
        } else if !ctrl && !alt && kf {
            let vp = self.last_canvas_size;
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
        } else if kdel {
            self.delete_selected();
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
                                if !self.rename_tab_buf.trim().is_empty() {
                                    // Applied below
                                }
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
                        let btn = egui::Button::new(egui::RichText::new(label).color(fg).size(12.0))
                            .fill(bg)
                            .corner_radius(5.0);
                        let resp = ui.add(btn);
                        if resp.clicked() {
                            select_idx = Some(idx);
                        }
                        if resp.double_clicked() {
                            start_rename = Some(idx);
                        }
                        if self.tabs.len() > 1 {
                            if ui
                                .small_button(egui::RichText::new("×").size(12.0).color(fg))
                                .clicked()
                            {
                                close_idx = Some(idx);
                            }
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
                            .on_hover_text("Selalu di atas (Always on Top)")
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

                        ui.menu_button("Menu", |ui| {
                            if ui.button("Tambah Gambar…").clicked() {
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
                            if ui.button("Buka (.rdesk)… (Ctrl+O)").clicked() {
                                ui.close_menu();
                                self.open_rdesk_dialog();
                            }
                            if ui.button("Simpan (.rdesk) (Ctrl+S)").clicked() {
                                ui.close_menu();
                                self.save_rdesk_dialog(false);
                            }
                            if ui.button("Simpan Sebagai…").clicked() {
                                ui.close_menu();
                                self.save_rdesk_dialog(true);
                            }
                            ui.separator();
                            if ui.button("Tata Ulang (Tidy)…").clicked() {
                                ui.close_menu();
                                self.tidy_open = !self.tidy_open;
                            }
                            if ui.button("Tampilkan Semua (F)").clicked() {
                                ui.close_menu();
                                let vp = self.last_canvas_size;
                                let b = self.active().all_bounds();
                                self.active_mut().fit_rect(b, vp, 1.5);
                            }
                            ui.checkbox(&mut self.locked, "Kunci Kanvas (L)");
                            ui.checkbox(&mut self.show_grid, "Titik Grid");
                            ui.separator();
                            ui.menu_button("Warna Latar", |ui| {
                                ui.horizontal(|ui| {
                                    for c in BG_PRESETS {
                                        let col = Color32::from_rgb(c[0], c[1], c[2]);
                                        let (r, resp) = ui.allocate_exact_size(
                                            vec2(22.0, 22.0),
                                            Sense::click(),
                                        );
                                        ui.painter().rect_filled(r, 4.0, col);
                                        if self.bg_color == c {
                                            ui.painter().rect_stroke(
                                                r,
                                                4.0,
                                                Stroke::new(2.0, Color32::from_rgb(143, 164, 255)),
                                                StrokeKind::Outside,
                                            );
                                        }
                                        if resp.clicked() {
                                            self.bg_color = c;
                                            ui.close_menu();
                                        }
                                    }
                                });
                            });
                            ui.menu_button("Batas Cache RAM/VRAM", |ui| {
                                for mb in [128usize, 256, 384, 512, 768, 1024] {
                                    let active = self.cache.budget_mb() == mb;
                                    if ui.selectable_label(active, format!("{} MB", mb)).clicked() {
                                        self.cache.set_budget_mb(mb);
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
                    let tab = &self.tabs[self.active_tab];
                    let zoom_pct = (tab.camera.zoom * 100.0).round() as i32;
                    if ui.small_button("−").clicked() {
                        let vp = self.last_canvas_size;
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
                        let vp = self.last_canvas_size;
                        self.active_mut()
                            .camera
                            .zoom_at(pos2(vp.x * 0.5, vp.y * 0.5), Pos2::ZERO, 1.0);
                    }
                    if ui.small_button("+").clicked() {
                        let vp = self.last_canvas_size;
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
                    if ui
                        .selectable_label(self.tool == Tool::Pan, tool_lbl)
                        .clicked()
                    {
                        self.tool = if self.tool == Tool::Select {
                            Tool::Pan
                        } else {
                            Tool::Select
                        };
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

    fn draw_canvas(&mut self, ctx: &Context) {
        let bg = Color32::from_rgb(self.bg_color[0], self.bg_color[1], self.bg_color[2]);
        let light_bg = is_light(self.bg_color);

        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(bg))
            .show(ctx, |ui| {
                let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
                let origin = rect.min;
                self.last_canvas_size = rect.size();
                let painter = ui.painter_at(rect);

                // Adaptive dot grid
                if self.show_grid {
                    let cam = self.active().camera;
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

                // Zoom with mouse wheel
                if resp.hovered() {
                    let scroll = ctx.input(|i| i.smooth_scroll_delta.y);
                    if scroll.abs() > 0.01 {
                        if let Some(ptr) = ctx.input(|i| i.pointer.hover_pos()) {
                            let nz = self.active().camera.zoom * (scroll * 0.0022).exp();
                            self.active_mut().camera.zoom_at(ptr, origin, nz);
                        }
                    }
                }

                // Pointer interaction
                self.handle_canvas_pointer(ctx, &resp, origin);

                // Render groups behind items
                let cam = self.active().camera;
                let gboxes = self.active().group_boxes();
                for (gid, (world_r, count)) in &gboxes {
                    let smin = cam.world_to_screen(
                        pos2(world_r.min.x - GROUP_PAD, world_r.min.y - GROUP_PAD),
                        origin,
                    );
                    let smax = cam.world_to_screen(
                        pos2(world_r.max.x + GROUP_PAD, world_r.max.y + GROUP_PAD),
                        origin,
                    );
                    let sr = Rect::from_min_max(smin, smax);
                    if !sr.intersects(rect) {
                        continue;
                    }
                    let (gname, gc) = self
                        .active()
                        .groups
                        .get(gid)
                        .map(|g| (g.name.clone(), g.color))
                        .unwrap_or_else(|| ("Grup".to_string(), GROUP_COLORS[0]));
                    painter.rect_filled(sr, 10.0, Color32::from_rgba_unmultiplied(gc[0], gc[1], gc[2], 140));
                    painter.rect_stroke(sr, 10.0, Stroke::new(1.0, Color32::from_white_alpha(38)), StrokeKind::Inside);
                    if sr.width() > 36.0 {
                        let title = format!("{} · {}", gname, count);
                        painter.text(
                            pos2(sr.min.x + 8.0, sr.min.y - 6.0),
                            Align2::LEFT_BOTTOM,
                            title,
                            FontId::proportional(12.0),
                            if light_bg { Color32::from_rgb(30, 30, 35) } else { Color32::from_rgb(220, 224, 232) },
                        );
                    }
                }

                // Viewport culling + lazy texture decode queue
                let mut visible_indices: Vec<(usize, f32)> = Vec::new();
                for (idx, it) in self.active().items.iter().enumerate() {
                    let smin = cam.world_to_screen(pos2(it.x, it.y), origin);
                    let smax = cam.world_to_screen(pos2(it.x + it.w, it.y + it.h), origin);
                    let sr = Rect::from_min_max(smin, smax);
                    if sr.intersects(rect) && sr.width() >= 1.5 && sr.height() >= 1.5 {
                        visible_indices.push((idx, sr.width() * sr.height()));
                    }
                }

                // Prioritize largest on-screen items for background decode
                let mut decode_order = visible_indices.clone();
                decode_order.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
                let mut requested_tex: HashMap<u64, Option<egui::TextureId>> = HashMap::new();
                let ppp = ctx.pixels_per_point();
                {
                    let tab = &self.tabs[self.active_tab];
                    for (idx, _) in decode_order {
                        let it = &tab.items[idx];
                        if let Some(asset_id) = it.asset_id() {
                            if let Some(meta) = tab.assets.get(&asset_id) {
                                let max_px = (it.w.max(it.h) * cam.zoom * ppp).max(1.0);
                                let tier = Tier::for_screen_px(max_px);
                                let tid = self.cache.get_or_request(meta, tier);
                                requested_tex.insert(asset_id, tid);
                            }
                        }
                    }
                }

                // Draw visible items in z-order
                let tab = &self.tabs[self.active_tab];
                for (idx, _) in visible_indices {
                    let it = &tab.items[idx];
                    let smin = cam.world_to_screen(pos2(it.x, it.y), origin);
                    let smax = cam.world_to_screen(pos2(it.x + it.w, it.y + it.h), origin);
                    let sr = Rect::from_min_max(smin, smax);

                    match &it.kind {
                        ItemKind::Note {
                            text,
                            color,
                            font_size,
                        } => {
                            let bg_col = Color32::from_rgb(color[0], color[1], color[2]);
                            painter.rect_filled(sr, 4.0, bg_col);
                            if sr.width() > 28.0 && sr.height() > 18.0 {
                                let display = if text.is_empty() {
                                    "Catatan kosong"
                                } else {
                                    text.as_str()
                                };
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
                        ItemKind::Image { asset_id } => {
                            if let Some(Some(tid)) = requested_tex.get(asset_id) {
                                draw_transformed_image(
                                    &painter,
                                    *tid,
                                    sr,
                                    it.rot_deg,
                                    it.flip_h,
                                    it.flip_v,
                                );
                            } else {
                                // Lightweight placeholder while background decode runs
                                painter.rect_filled(sr, 2.0, Color32::from_rgb(32, 34, 42));
                                if sr.width() > 24.0 {
                                    painter.rect_stroke(
                                        sr,
                                        2.0,
                                        Stroke::new(1.0, Color32::from_white_alpha(20)),
                                        StrokeKind::Inside,
                                    );
                                }
                            }
                        }
                    }
                }

                // Draw selection overlay & scale handle
                if let Some(wb) = self.active().selection_bounds() {
                    let accent = Color32::from_rgb(143, 164, 255);
                    if self.active().selected.len() > 1 && self.active().selected.len() <= 60 {
                        for it in &self.active().items {
                            if self.active().selected.contains(&it.id) {
                                let sr = Rect::from_min_max(
                                    cam.world_to_screen(pos2(it.x, it.y), origin),
                                    cam.world_to_screen(pos2(it.x + it.w, it.y + it.h), origin),
                                );
                                painter.rect_stroke(
                                    sr,
                                    1.0,
                                    Stroke::new(1.2, accent.gamma_multiply(0.65)),
                                    StrokeKind::Outside,
                                );
                            }
                        }
                    }
                    let sb = Rect::from_min_max(
                        cam.world_to_screen(wb.min, origin),
                        cam.world_to_screen(wb.max, origin),
                    );
                    painter.rect_stroke(sb, 2.0, Stroke::new(1.6, accent), StrokeKind::Outside);
                    if !self.locked {
                        painter.circle_filled(sb.max, 7.0, Color32::WHITE);
                        painter.circle_stroke(sb.max, 7.0, Stroke::new(2.5, accent));
                    }
                }

                // Rubber-band box select
                if let Some(DragState::BoxSelect {
                    start_screen,
                    cur_screen,
                    ..
                }) = self.drag
                {
                    let br = Rect::from_two_pos(start_screen, cur_screen);
                    let accent = Color32::from_rgb(143, 164, 255);
                    painter.rect_filled(br, 2.0, Color32::from_rgba_unmultiplied(143, 164, 255, 32));
                    painter.rect_stroke(br, 2.0, Stroke::new(1.2, accent), StrokeKind::Inside);
                }

                // Empty board hint
                if self.active().items.is_empty() {
                    let muted = if light_bg {
                        Color32::from_rgb(90, 94, 102)
                    } else {
                        Color32::from_rgb(138, 145, 158)
                    };
                    let title_col = if light_bg {
                        Color32::from_rgb(30, 32, 36)
                    } else {
                        Color32::from_rgb(236, 238, 242)
                    };
                    painter.text(
                        rect.center() - vec2(0.0, 14.0),
                        Align2::CENTER_CENTER,
                        "Papan kosong",
                        FontId::proportional(18.0),
                        title_col,
                    );
                    painter.text(
                        rect.center() + vec2(0.0, 12.0),
                        Align2::CENTER_CENTER,
                        "Seret gambar / folder ke sini, atau buka Menu → Tambah Gambar / Folder",
                        FontId::proportional(12.5),
                        muted,
                    );
                }

                // Right-click context menu
                resp.context_menu(|ui| {
                    let has_sel = !self.active().selected.is_empty();
                    if ui.button("Tambah Gambar…").clicked() {
                        ui.close_menu();
                        self.open_files_dialog();
                    }
                    if ui.button("Tambah Folder…").clicked() {
                        ui.close_menu();
                        self.open_folder_dialog();
                    }
                    if ui.button("Tambah Catatan").clicked() {
                        ui.close_menu();
                        let ptr = ctx.input(|i| i.pointer.latest_pos());
                        let wpos = ptr.map(|p| self.active().camera.screen_to_world(p, origin));
                        self.add_note(wpos);
                    }
                    ui.separator();
                    if ui.add_enabled(has_sel && !self.locked, egui::Button::new("Putar 90° (R)")).clicked() {
                        ui.close_menu();
                        self.rotate_selected(90);
                    }
                    if ui.add_enabled(has_sel && !self.locked, egui::Button::new("Balik Horizontal (Alt+H)")).clicked() {
                        ui.close_menu();
                        self.flip_selected(true);
                    }
                    if ui.add_enabled(has_sel && !self.locked, egui::Button::new("Balik Vertikal (Alt+V)")).clicked() {
                        ui.close_menu();
                        self.flip_selected(false);
                    }
                    if ui.add_enabled(has_sel && !self.locked, egui::Button::new("Duplikat (Ctrl+D)")).clicked() {
                        ui.close_menu();
                        self.duplicate_selected();
                    }
                    if ui.add_enabled(has_sel && !self.locked, egui::Button::new("Ke Depan")).clicked() {
                        ui.close_menu();
                        self.order_selected(true);
                    }
                    if ui.add_enabled(has_sel && !self.locked, egui::Button::new("Ke Belakang")).clicked() {
                        ui.close_menu();
                        self.order_selected(false);
                    }
                    ui.separator();
                    if ui.add_enabled(self.active().selected.len() >= 2 && !self.locked, egui::Button::new("Kelompokkan (Ctrl+G)")).clicked() {
                        ui.close_menu();
                        self.group_selected();
                    }
                    if ui.add_enabled(has_sel && !self.locked, egui::Button::new("Lepas dari Grup")).clicked() {
                        ui.close_menu();
                        self.ungroup_selected();
                    }
                    if ui.button("Tata Ulang (Tidy)…").clicked() {
                        ui.close_menu();
                        self.tidy_open = true;
                    }
                    ui.separator();
                    if ui.add_enabled(has_sel && !self.locked, egui::Button::new("Hapus (Del)")).clicked() {
                        ui.close_menu();
                        self.delete_selected();
                    }
                });
            });
    }

    fn handle_canvas_pointer(&mut self, ctx: &Context, resp: &egui::Response, origin: Pos2) {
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

        let Some(pos) = ptr_pos else {
            return;
        };

        let start_pan = (resp.hovered() || self.drag.is_none())
            && (middle_down || (primary_pressed && (self.space_held || self.tool == Tool::Pan)));

        if self.drag.is_none() {
            if start_pan && resp.hovered() {
                let cam = self.active().camera;
                self.drag = Some(DragState::Pan {
                    start_screen: pos,
                    start_cam_x: cam.x,
                    start_cam_y: cam.y,
                });
            } else if primary_pressed && resp.hovered() {
                // Check scale handle first
                if !self.locked {
                    if let Some(wb) = self.active().selection_bounds() {
                        let hs = self.active().camera.world_to_screen(wb.max, origin);
                        if pos.distance(hs) <= 13.0 {
                            let origins = self
                                .active()
                                .items
                                .iter()
                                .filter(|i| self.active().selected.contains(&i.id))
                                .map(|i| {
                                    let fs = match i.kind {
                                        ItemKind::Note { font_size, .. } => Some(font_size),
                                        ItemKind::Image { .. } => None,
                                    };
                                    (i.id, i.x, i.y, i.w, i.h, fs)
                                })
                                .collect();
                            self.drag = Some(DragState::Scale {
                                bounds: wb,
                                origins,
                                pushed_undo: false,
                            });
                            return;
                        }
                    }
                }

                // Hit-test items top-down
                let wpos = self.active().camera.screen_to_world(pos, origin);
                let hit = self
                    .active()
                    .items
                    .iter()
                    .rev()
                    .find(|i| i.world_rect().contains(wpos))
                    .map(|i| (i.id, i.group_id, i.is_note()));

                if let Some((hit_id, hit_gid, is_note)) = hit {
                    // Double-click note to edit
                    let now = Instant::now();
                    if let Some((lid, lt)) = self.last_click {
                        if lid == hit_id && now.duration_since(lt) < Duration::from_millis(380) && is_note && !self.locked {
                            if let Some(it) = self.active().items.iter().find(|i| i.id == hit_id) {
                                if let ItemKind::Note { text, color, font_size } = &it.kind {
                                    self.note_editor = Some(NoteEditor {
                                        item_id: hit_id,
                                        text: text.clone(),
                                        color: *color,
                                        font_size: *font_size,
                                    });
                                }
                            }
                            self.last_click = None;
                            return;
                        }
                    }
                    self.last_click = Some((hit_id, now));

                    let tab = self.active_mut();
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
                            start_world: wpos,
                            origins,
                            pushed_undo: false,
                        });
                    }
                } else {
                    self.drag = Some(DragState::BoxSelect {
                        start_screen: pos,
                        cur_screen: pos,
                        additive: shift,
                    });
                }
            }
        }

        // Update active drag
        if let Some(mut ds) = self.drag.take() {
            match &mut ds {
                DragState::Pan {
                    start_screen,
                    start_cam_x,
                    start_cam_y,
                } => {
                    if middle_down || primary_down {
                        let dx = pos.x - start_screen.x;
                        let dy = pos.y - start_screen.y;
                        let tab = self.active_mut();
                        tab.camera.x = *start_cam_x + dx;
                        tab.camera.y = *start_cam_y + dy;
                        self.drag = Some(ds);
                    }
                }
                DragState::Move {
                    start_world,
                    origins,
                    pushed_undo,
                } => {
                    if primary_down {
                        let wpos = self.active().camera.screen_to_world(pos, origin);
                        let dx = wpos.x - start_world.x;
                        let dy = wpos.y - start_world.y;
                        if !*pushed_undo && (dx.abs() > 1.5 || dy.abs() > 1.5) {
                            self.active_mut().push_undo();
                            *pushed_undo = true;
                        }
                        if *pushed_undo {
                            let map: HashMap<u64, (f32, f32)> =
                                origins.iter().map(|&(id, x, y)| (id, (x, y))).collect();
                            for it in &mut self.active_mut().items {
                                if let Some(&(ox, oy)) = map.get(&it.id) {
                                    it.x = ox + dx;
                                    it.y = oy + dy;
                                }
                            }
                        }
                        self.drag = Some(ds);
                    }
                }
                DragState::Scale {
                    bounds,
                    origins,
                    pushed_undo,
                } => {
                    if primary_down {
                        if !*pushed_undo {
                            self.active_mut().push_undo();
                            *pushed_undo = true;
                        }
                        let wpos = self.active().camera.screen_to_world(pos, origin);
                        let s = ((wpos.x - bounds.min.x) / bounds.width().max(1.0)).max(0.04);
                        let map: HashMap<u64, (f32, f32, f32, f32, Option<f32>)> = origins
                            .iter()
                            .map(|&(id, x, y, w, h, fs)| (id, (x, y, w, h, fs)))
                            .collect();
                        for it in &mut self.active_mut().items {
                            if let Some(&(ox, oy, ow, oh, ofs)) = map.get(&it.id) {
                                it.x = bounds.min.x + (ox - bounds.min.x) * s;
                                it.y = bounds.min.y + (oy - bounds.min.y) * s;
                                it.w = ow * s;
                                it.h = oh * s;
                                if let (Some(fs0), ItemKind::Note { font_size, .. }) =
                                    (ofs, &mut it.kind)
                                {
                                    *font_size = (fs0 * s).clamp(8.0, 300.0);
                                }
                            }
                        }
                        self.drag = Some(ds);
                    }
                }
                DragState::BoxSelect {
                    start_screen,
                    cur_screen,
                    additive,
                } => {
                    *cur_screen = pos;
                    if primary_released {
                        let br = Rect::from_two_pos(*start_screen, *cur_screen);
                        if br.width() < 4.0 && br.height() < 4.0 {
                            if !*additive {
                                self.active_mut().selected.clear();
                            }
                        } else {
                            let w0 = self.active().camera.screen_to_world(br.min, origin);
                            let w1 = self.active().camera.screen_to_world(br.max, origin);
                            let wr = Rect::from_two_pos(w0, w1);
                            let tab = self.active_mut();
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
            }
        }
    }

    fn draw_dialogs(&mut self, ctx: &Context) {
        // Tidy panel
        if self.tidy_open {
            let mut open = self.tidy_open;
            let mut run = false;
            egui::Window::new("Tata Ulang (Tidy)")
                .open(&mut open)
                .resizable(false)
                .collapsible(false)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.tidy_mode, TidyMode::Rows, "Baris");
                        ui.selectable_value(&mut self.tidy_mode, TidyMode::Justified, "Rata Baris");
                        ui.selectable_value(&mut self.tidy_mode, TidyMode::Columns, "Kolom");
                    });
                    ui.add(egui::Slider::new(&mut self.tidy_gap, 0.0..=48.0).text("Jarak (px)"));
                    ui.horizontal(|ui| {
                        if ui.button("Terapkan").clicked() {
                            run = true;
                        }
                    });
                });
            self.tidy_open = open;
            if run {
                self.apply_tidy();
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
                                ui.painter().rect_stroke(
                                    r,
                                    10.0,
                                    Stroke::new(2.0, Color32::from_rgb(143, 164, 255)),
                                    StrokeKind::Outside,
                                );
                            }
                            if resp.clicked() {
                                ed.color = c;
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.button("Simpan").clicked() {
                            apply = true;
                            keep = false;
                        }
                        if ui.button("Tutup").clicked() {
                            keep = false;
                        }
                    });
                });
            if apply {
                let tab = self.active_mut();
                tab.push_undo();
                if let Some(it) = tab.items.iter_mut().find(|i| i.id == ed.item_id) {
                    it.kind = ItemKind::Note {
                        text: ed.text.clone(),
                        color: ed.color,
                        font_size: ed.font_size,
                    };
                }
            }
            if keep {
                self.note_editor = Some(ed);
            }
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
                        for c in GROUP_COLORS {
                            let col = Color32::from_rgb(c[0], c[1], c[2]);
                            let (r, resp) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
                            ui.painter().rect_filled(r, 10.0, col);
                            if ed.color == c {
                                ui.painter().rect_stroke(
                                    r,
                                    10.0,
                                    Stroke::new(2.0, Color32::from_rgb(143, 164, 255)),
                                    StrokeKind::Outside,
                                );
                            }
                            if resp.clicked() {
                                ed.color = c;
                            }
                        }
                    });
                    ui.horizontal(|ui| {
                        if ui.button("OK").clicked() {
                            apply = true;
                            keep = false;
                        }
                        if ui.button("Tutup").clicked() {
                            keep = false;
                        }
                    });
                });
            if apply {
                if let Some(g) = self.active_mut().groups.get_mut(&ed.group_id) {
                    g.name = ed.name.trim().to_string();
                    g.color = ed.color;
                }
            }
            if keep {
                self.group_editor = Some(ed);
            }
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
        let uploaded = self.cache.poll_uploads(ctx);

        self.handle_shortcuts(ctx);
        self.handle_dropped_files(ctx);

        self.draw_tab_bar(ctx);
        self.draw_status_bar(ctx);
        self.draw_canvas(ctx);
        self.draw_dialogs(ctx);

        // Keep requesting repaint only while background decodes are pending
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
    mesh.colored_vertex(rot(-hw, -hh), pos2(u0, v0), Color32::WHITE);
    mesh.colored_vertex(rot(hw, -hh), pos2(u1, v0), Color32::WHITE);
    mesh.colored_vertex(rot(hw, hh), pos2(u1, v1), Color32::WHITE);
    mesh.colored_vertex(rot(-hw, hh), pos2(u0, v1), Color32::WHITE);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(Shape::mesh(mesh));
}
