use egui::{pos2, Pos2, Rect, Vec2};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

pub const NOTE_COLORS: [[u8; 3]; 8] = [
    [255, 226, 122],
    [255, 179, 193],
    [184, 230, 168],
    [168, 212, 255],
    [255, 196, 138],
    [211, 184, 255],
    [244, 244, 240],
    [43, 47, 58],
];

pub const GROUP_COLORS: [[u8; 3]; 12] = [
    [43, 47, 58],
    [61, 47, 63],
    [74, 53, 53],
    [74, 67, 50],
    [47, 70, 56],
    [46, 71, 82],
    [46, 59, 99],
    [69, 50, 98],
    [236, 238, 242],
    [255, 255, 255],
    [11, 12, 14],
    [107, 114, 128],
];

pub const BG_PRESETS: [[u8; 3]; 6] = [
    [18, 19, 22],
    [30, 32, 38],
    [44, 44, 46],
    [11, 12, 14],
    [217, 214, 207],
    [240, 239, 233],
];

pub const VP_COLORS: [[u8; 3]; 4] = [
    [79, 195, 247],
    [255, 171, 64],
    [105, 240, 174],
    [255, 138, 128],
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ValueFilter {
    None,
    Gray,
    V2,
    V3,
    V4,
}

impl ValueFilter {
    pub fn label(self) -> &'static str {
        match self {
            ValueFilter::None => "Normal",
            ValueFilter::Gray => "Abu-abu",
            ValueFilter::V2 => "2-Tone",
            ValueFilter::V3 => "3-Tone",
            ValueFilter::V4 => "4-Tone",
        }
    }

    #[inline]
    pub fn apply_rgb(self, r: u8, g: u8, b: u8) -> [u8; 3] {
        if self == ValueFilter::None {
            return [r, g, b];
        }
        let l = (0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32).clamp(0.0, 255.0);
        let v = match self {
            ValueFilter::None => unreachable!(),
            ValueFilter::Gray => l as u8,
            ValueFilter::V2 => {
                if l < 128.0 { 15 } else { 240 }
            }
            ValueFilter::V3 => {
                if l < 85.0 { 20 } else if l < 170.0 { 128 } else { 240 }
            }
            ValueFilter::V4 => {
                if l < 64.0 { 13 } else if l < 128.0 { 89 } else if l < 192.0 { 166 } else { 242 }
            }
        };
        [v, v, v]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum QualMode {
    Low,
    Normal,
    High,
}

impl QualMode {
    pub fn label(self) -> &'static str {
        match self {
            QualMode::Low => "Rendah",
            QualMode::Normal => "Normal",
            QualMode::High => "Tinggi",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AssetKind {
    Image,
    Video,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Camera {
    pub x: f32,
    pub y: f32,
    pub zoom: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            x: 640.0,
            y: 390.0,
            zoom: 1.0,
        }
    }
}

impl Camera {
    pub const MIN_ZOOM: f32 = 0.01;
    pub const MAX_ZOOM: f32 = 32.0;

    #[inline]
    pub fn world_to_screen(&self, p: Pos2, origin: Pos2) -> Pos2 {
        pos2(
            origin.x + p.x * self.zoom + self.x,
            origin.y + p.y * self.zoom + self.y,
        )
    }

    #[inline]
    pub fn screen_to_world(&self, p: Pos2, origin: Pos2) -> Pos2 {
        pos2(
            (p.x - origin.x - self.x) / self.zoom,
            (p.y - origin.y - self.y) / self.zoom,
        )
    }

    pub fn zoom_at(&mut self, screen_pos: Pos2, origin: Pos2, new_zoom: f32) {
        let nz = new_zoom.clamp(Self::MIN_ZOOM, Self::MAX_ZOOM);
        let local_x = screen_pos.x - origin.x;
        let local_y = screen_pos.y - origin.y;
        let k = nz / self.zoom;
        self.x = local_x - (local_x - self.x) * k;
        self.y = local_y - (local_y - self.y) * k;
        self.zoom = nz;
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AssetMeta {
    pub id: u64,
    pub name: String,
    pub kind: AssetKind,
    pub width: u32,
    pub height: u32,
    pub disk_path: Option<PathBuf>,
    pub archive_path: Option<PathBuf>,
    pub archive_entry: Option<String>,
    /// Cached thumbnail file on disk (used for video frames or legacy imports).
    pub thumb_path: Option<PathBuf>,
    /// Seek position in seconds for video thumbnail extraction.
    #[serde(default)]
    pub video_thumb_sec: f32,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct VpPoint {
    pub u: f32,
    pub v: f32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PerspectiveGuide {
    /// 1, 2, 3, or 4 vanishing points
    pub mode: u8,
    pub vps: Vec<VpPoint>,
    /// Number of radial rays per vanishing point (6..=36)
    pub rays: u32,
    /// Opacity (0.15..=1.0)
    pub opacity: f32,
    pub locked: bool,
}

impl PerspectiveGuide {
    pub fn default_for(mode: u8) -> Self {
        let vps = match mode {
            1 => vec![VpPoint { u: 0.5, v: 0.48 }],
            2 => vec![VpPoint { u: 0.12, v: 0.48 }, VpPoint { u: 0.88, v: 0.48 }],
            3 => vec![
                VpPoint { u: 0.1, v: 0.42 },
                VpPoint { u: 0.9, v: 0.42 },
                VpPoint { u: 0.5, v: 0.92 },
            ],
            _ => vec![
                VpPoint { u: 0.08, v: 0.5 },
                VpPoint { u: 0.92, v: 0.5 },
                VpPoint { u: 0.5, v: 0.08 },
                VpPoint { u: 0.5, v: 0.92 },
            ],
        };
        Self {
            mode: mode.clamp(1, 4),
            vps,
            rays: 12,
            opacity: 0.72,
            locked: false,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ItemKind {
    Media {
        asset_id: u64,
    },
    Note {
        text: String,
        color: [u8; 3],
        font_size: f32,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CanvasItem {
    pub id: u64,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub rot_deg: i32,
    pub flip_h: bool,
    pub flip_v: bool,
    pub group_id: Option<u64>,
    #[serde(default)]
    pub pf: Option<PerspectiveGuide>,
    pub kind: ItemKind,
}

impl CanvasItem {
    #[inline]
    pub fn world_rect(&self) -> Rect {
        Rect::from_min_size(pos2(self.x, self.y), Vec2::new(self.w, self.h))
    }

    #[inline]
    pub fn is_note(&self) -> bool {
        matches!(self.kind, ItemKind::Note { .. })
    }

    #[inline]
    pub fn asset_id(&self) -> Option<u64> {
        match self.kind {
            ItemKind::Media { asset_id } => Some(asset_id),
            ItemKind::Note { .. } => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GroupInfo {
    pub id: u64,
    pub name: String,
    pub color: [u8; 3],
}

#[derive(Clone, Debug)]
pub struct BoardSnapshot {
    pub items: Vec<CanvasItem>,
    pub groups: HashMap<u64, GroupInfo>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TidyMode {
    Rows,
    Justified,
    Columns,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TidyOrder {
    Position,
    Inserted,
    Name,
    Luminance,
    Hue,
    Random,
}

impl TidyOrder {
    pub fn label(self) -> &'static str {
        match self {
            TidyOrder::Position => "Posisi sekarang",
            TidyOrder::Inserted => "Urutan masuk",
            TidyOrder::Name => "Nama file",
            TidyOrder::Luminance => "Kecerahan",
            TidyOrder::Hue => "Warna",
            TidyOrder::Random => "Acak",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SplitMode {
    Off,
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DupMode {
    Exact,
    Similar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DupKeep {
    BestRes,
    First,
    Last,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlideshowMode {
    Canvas,
    Focus,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PortableConfig {
    pub bg_color: [u8; 3],
    pub show_grid: bool,
    pub show_tab_bar: bool,
    pub cache_budget_mb: usize,
    pub qual_mode: QualMode,
    pub ui_scale: f32,
    pub pal_count: usize,
    pub pal_ignore_bg: bool,
    pub ss_duration_sec: f32,
    pub ss_random: bool,
    pub ss_focus_mode: bool,
}

impl Default for PortableConfig {
    fn default() -> Self {
        Self {
            bg_color: BG_PRESETS[0],
            show_grid: true,
            show_tab_bar: true,
            cache_budget_mb: 384,
            qual_mode: QualMode::Normal,
            ui_scale: 1.0,
            pal_count: 12,
            pal_ignore_bg: true,
            ss_duration_sec: 5.0,
            ss_random: false,
            ss_focus_mode: false,
        }
    }
}

pub struct Tab {
    pub name: String,
    pub file_path: Option<PathBuf>,
    pub items: Vec<CanvasItem>,
    pub groups: HashMap<u64, GroupInfo>,
    pub assets: HashMap<u64, AssetMeta>,
    pub camera: Camera,
    /// Secondary camera used when split-screen views the same tab.
    pub mirror_camera: Camera,
    pub selected: HashSet<u64>,
    pub undo_stack: Vec<BoardSnapshot>,
    pub redo_stack: Vec<BoardSnapshot>,
    pub dirty: bool,
    pub next_note_color: usize,
    pub next_group_color: usize,
}

impl Tab {
    pub fn new(name: String) -> Self {
        Self {
            name,
            file_path: None,
            items: Vec::new(),
            groups: HashMap::new(),
            assets: HashMap::new(),
            camera: Camera::default(),
            mirror_camera: Camera::default(),
            selected: HashSet::new(),
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            dirty: false,
            next_note_color: 0,
            next_group_color: 0,
        }
    }

    pub fn push_undo(&mut self) {
        self.undo_stack.push(BoardSnapshot {
            items: self.items.clone(),
            groups: self.groups.clone(),
        });
        if self.undo_stack.len() > 60 {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
        self.dirty = true;
    }

    pub fn undo(&mut self) -> bool {
        if let Some(prev) = self.undo_stack.pop() {
            self.redo_stack.push(BoardSnapshot {
                items: self.items.clone(),
                groups: self.groups.clone(),
            });
            self.items = prev.items;
            self.groups = prev.groups;
            self.prune_selection();
            self.dirty = true;
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        if let Some(next) = self.redo_stack.pop() {
            self.undo_stack.push(BoardSnapshot {
                items: self.items.clone(),
                groups: self.groups.clone(),
            });
            self.items = next.items;
            self.groups = next.groups;
            self.prune_selection();
            self.dirty = true;
            true
        } else {
            false
        }
    }

    pub fn prune_selection(&mut self) {
        let valid: HashSet<u64> = self.items.iter().map(|i| i.id).collect();
        self.selected.retain(|id| valid.contains(id));
    }

    pub fn selection_bounds(&self) -> Option<Rect> {
        let mut r: Option<Rect> = None;
        for it in &self.items {
            if self.selected.contains(&it.id) {
                r = Some(match r {
                    Some(acc) => acc.union(it.world_rect()),
                    None => it.world_rect(),
                });
            }
        }
        r
    }

    pub fn all_bounds(&self) -> Option<Rect> {
        let mut r: Option<Rect> = None;
        for it in &self.items {
            r = Some(match r {
                Some(acc) => acc.union(it.world_rect()),
                None => it.world_rect(),
            });
        }
        r
    }

    pub fn fit_camera_to(rect: Option<Rect>, viewport_size: Vec2, max_zoom: f32) -> Camera {
        match rect {
            None => Camera {
                x: viewport_size.x * 0.5,
                y: viewport_size.y * 0.5,
                zoom: 1.0,
            },
            Some(b) => {
                let pad = 56.0;
                let avail_w = (viewport_size.x - pad * 2.0).max(60.0);
                let avail_h = (viewport_size.y - pad * 2.0).max(60.0);
                let bw = b.width().max(1.0);
                let bh = b.height().max(1.0);
                let z = (avail_w / bw)
                    .min(avail_h / bh)
                    .min(max_zoom)
                    .clamp(Camera::MIN_ZOOM, Camera::MAX_ZOOM);
                Camera {
                    zoom: z,
                    x: (viewport_size.x - bw * z) * 0.5 - b.min.x * z,
                    y: (viewport_size.y - bh * z) * 0.5 - b.min.y * z,
                }
            }
        }
    }

    pub fn fit_rect(&mut self, rect: Option<Rect>, viewport_size: Vec2, max_zoom: f32) {
        self.camera = Self::fit_camera_to(rect, viewport_size, max_zoom);
    }

    pub fn group_boxes(&self) -> HashMap<u64, (Rect, usize)> {
        let mut map: HashMap<u64, (Rect, usize)> = HashMap::new();
        for it in &self.items {
            if let Some(gid) = it.group_id {
                map.entry(gid)
                    .and_modify(|(r, n)| {
                        *r = r.union(it.world_rect());
                        *n += 1;
                    })
                    .or_insert((it.world_rect(), 1));
            }
        }
        map
    }
}

pub fn ink_color(rgb: [u8; 3]) -> egui::Color32 {
    let lum = 0.299 * rgb[0] as f32 + 0.587 * rgb[1] as f32 + 0.114 * rgb[2] as f32;
    if lum > 150.0 {
        egui::Color32::from_rgb(29, 29, 31)
    } else {
        egui::Color32::from_rgb(242, 242, 242)
    }
}

pub fn is_light(rgb: [u8; 3]) -> bool {
    let lum = 0.299 * rgb[0] as f32 + 0.587 * rgb[1] as f32 + 0.114 * rgb[2] as f32;
    lum > 140.0
}
