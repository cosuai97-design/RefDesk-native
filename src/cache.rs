use crate::model::{AssetKind, AssetMeta, QualMode, ValueFilter};
use crossbeam_channel::{bounded, Receiver, Sender};
use egui::{ColorImage, Context, TextureHandle, TextureOptions};
use image::imageops::FilterType;
use image::{DynamicImage, ImageReader};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use zip::ZipArchive;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Tier {
    Thumb, // <= 256 px
    Mid,   // <= 768 px
    High,  // <= 2048 px
}

impl Tier {
    pub fn max_side(self) -> u32 {
        match self {
            Tier::Thumb => 256,
            Tier::Mid => 768,
            Tier::High => 2048,
        }
    }

    pub fn for_screen_px(screen_px: f32, qual: QualMode) -> Self {
        match qual {
            QualMode::Low => Tier::Thumb,
            QualMode::Normal => {
                if screen_px <= 260.0 {
                    Tier::Thumb
                } else if screen_px <= 900.0 {
                    Tier::Mid
                } else {
                    Tier::High
                }
            }
            QualMode::High => {
                if screen_px <= 180.0 {
                    Tier::Thumb
                } else {
                    Tier::High
                }
            }
        }
    }
}

struct DecodeJob {
    asset_id: u64,
    kind: AssetKind,
    tier: Tier,
    filter: ValueFilter,
    disk_path: Option<PathBuf>,
    archive_path: Option<PathBuf>,
    archive_entry: Option<String>,
    thumb_path: Option<PathBuf>,
    video_thumb_sec: f32,
}

struct DecodeResult {
    asset_id: u64,
    tier: Tier,
    filter: ValueFilter,
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

pub struct TextureEntry {
    pub handle: TextureHandle,
    pub tier: Tier,
    pub filter: ValueFilter,
    pub bytes: usize,
    pub last_used: u64,
}

/// Shared disk-backed, LRU-evicting GPU texture cache with strict byte budget.
pub struct TextureCache {
    entries: HashMap<u64, TextureEntry>,
    in_flight: HashSet<(u64, Tier, ValueFilter)>,
    req_tx: Sender<DecodeJob>,
    res_rx: Receiver<DecodeResult>,
    pub used_bytes: usize,
    pub budget_bytes: usize,
    tick: u64,
    pub max_uploads_per_frame: usize,
}

impl TextureCache {
    pub fn new(budget_mb: usize) -> Self {
        let (req_tx, req_rx) = bounded::<DecodeJob>(96);
        let (res_tx, res_rx) = bounded::<DecodeResult>(48);

        let workers = thread::available_parallelism()
            .map(|n| (n.get() / 2).clamp(2, 4))
            .unwrap_or(2);

        for _ in 0..workers {
            let rx = req_rx.clone();
            let tx = res_tx.clone();
            thread::spawn(move || {
                while let Ok(job) = rx.recv() {
                    if let Some(res) = decode_job(&job) {
                        let _ = tx.send(res);
                    }
                }
            });
        }

        Self {
            entries: HashMap::new(),
            in_flight: HashSet::new(),
            req_tx,
            res_rx,
            used_bytes: 0,
            budget_bytes: budget_mb * 1024 * 1024,
            tick: 1,
            max_uploads_per_frame: 4,
        }
    }

    pub fn set_budget_mb(&mut self, mb: usize) {
        self.budget_bytes = mb.clamp(64, 2048) * 1024 * 1024;
        self.evict_if_needed();
    }

    pub fn budget_mb(&self) -> usize {
        self.budget_bytes / (1024 * 1024)
    }

    pub fn loaded_count(&self) -> usize {
        self.entries.len()
    }

    pub fn in_flight_count(&self) -> usize {
        self.in_flight.len()
    }

    pub fn begin_frame(&mut self) {
        self.tick = self.tick.wrapping_add(1);
    }

    pub fn invalidate_asset(&mut self, id: u64) {
        if let Some(old) = self.entries.remove(&id) {
            self.used_bytes = self.used_bytes.saturating_sub(old.bytes);
        }
    }

    pub fn poll_uploads(&mut self, ctx: &Context, active_filter: ValueFilter) -> bool {
        let mut uploaded = 0usize;
        let mut any = false;
        while uploaded < self.max_uploads_per_frame {
            match self.res_rx.try_recv() {
                Ok(res) => {
                    self.in_flight.remove(&(res.asset_id, res.tier, res.filter));
                    if res.filter != active_filter {
                        continue;
                    }
                    if let Some(existing) = self.entries.get(&res.asset_id) {
                        if existing.filter == res.filter && existing.tier >= res.tier {
                            continue;
                        }
                    }
                    let bytes = res.rgba.len();
                    let img =
                        ColorImage::from_rgba_unmultiplied([res.width, res.height], &res.rgba);
                    let name = format!("asset_{}", res.asset_id);
                    let handle = ctx.load_texture(name, img, TextureOptions::LINEAR);
                    if let Some(old) = self.entries.insert(
                        res.asset_id,
                        TextureEntry {
                            handle,
                            tier: res.tier,
                            filter: res.filter,
                            bytes,
                            last_used: self.tick,
                        },
                    ) {
                        self.used_bytes = self.used_bytes.saturating_sub(old.bytes);
                    }
                    self.used_bytes += bytes;
                    uploaded += 1;
                    any = true;
                }
                Err(_) => break,
            }
        }
        self.evict_if_needed();
        any
    }

    pub fn get_or_request(
        &mut self,
        meta: &AssetMeta,
        desired_tier: Tier,
        filter: ValueFilter,
    ) -> Option<egui::TextureId> {
        let mut current = None;
        let tex_id = if let Some(entry) = self.entries.get_mut(&meta.id) {
            entry.last_used = self.tick;
            current = Some((entry.tier, entry.filter));
            Some(entry.handle.id())
        } else {
            None
        };

        let need_decode = match current {
            None => true,
            Some((cur_tier, cur_filter)) => cur_filter != filter || cur_tier < desired_tier,
        };

        if need_decode && !self.in_flight.contains(&(meta.id, desired_tier, filter)) {
            let job = DecodeJob {
                asset_id: meta.id,
                kind: meta.kind,
                tier: desired_tier,
                filter,
                disk_path: meta.disk_path.clone(),
                archive_path: meta.archive_path.clone(),
                archive_entry: meta.archive_entry.clone(),
                thumb_path: meta.thumb_path.clone(),
                video_thumb_sec: meta.video_thumb_sec,
            };
            if self.req_tx.try_send(job).is_ok() {
                self.in_flight.insert((meta.id, desired_tier, filter));
            }
        }

        tex_id
    }

    pub fn remove_unused(&mut self, valid_ids: &HashSet<u64>) {
        let to_remove: Vec<u64> = self
            .entries
            .keys()
            .copied()
            .filter(|id| !valid_ids.contains(id))
            .collect();
        for id in to_remove {
            if let Some(old) = self.entries.remove(&id) {
                self.used_bytes = self.used_bytes.saturating_sub(old.bytes);
            }
        }
    }

    pub fn purge_all(&mut self) {
        self.entries.clear();
        self.used_bytes = 0;
    }

    fn evict_if_needed(&mut self) {
        if self.used_bytes <= self.budget_bytes {
            return;
        }
        let target = (self.budget_bytes as f64 * 0.80) as usize;
        let mut candidates: Vec<(u64, u64)> = self
            .entries
            .iter()
            .map(|(&id, e)| (id, e.last_used))
            .collect();
        candidates.sort_by_key(|&(_, last_used)| last_used);

        let cur_tick = self.tick;
        for (id, last_used) in candidates {
            if self.used_bytes <= target {
                break;
            }
            if last_used >= cur_tick {
                continue;
            }
            if let Some(old) = self.entries.remove(&id) {
                self.used_bytes = self.used_bytes.saturating_sub(old.bytes);
            }
        }

        if self.used_bytes > self.budget_bytes {
            let mut all: Vec<(u64, u64)> = self
                .entries
                .iter()
                .map(|(&id, e)| (id, e.last_used))
                .collect();
            all.sort_by_key(|&(_, last_used)| last_used);
            for (id, _) in all {
                if self.used_bytes <= self.budget_bytes {
                    break;
                }
                if let Some(old) = self.entries.remove(&id) {
                    self.used_bytes = self.used_bytes.saturating_sub(old.bytes);
                }
            }
        }
    }
}

pub fn load_dynamic_image(meta: &AssetMeta) -> Option<DynamicImage> {
    if let Some(ref thumb) = meta.thumb_path {
        if meta.kind == AssetKind::Video && thumb.exists() {
            return ImageReader::open(thumb)
                .ok()?
                .with_guessed_format()
                .ok()?
                .decode()
                .ok();
        }
    }
    if let Some(ref path) = meta.disk_path {
        if meta.kind == AssetKind::Video {
            return extract_video_frame_ffmpeg(path, meta.video_thumb_sec);
        }
        ImageReader::open(path)
            .ok()?
            .with_guessed_format()
            .ok()?
            .decode()
            .ok()
    } else if let (Some(ref arch_path), Some(ref entry_name)) =
        (&meta.archive_path, &meta.archive_entry)
    {
        let file = File::open(arch_path).ok()?;
        let mut zip = ZipArchive::new(file).ok()?;
        let mut entry = zip.by_name(entry_name).ok()?;
        let mut buf = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut buf).ok()?;
        if meta.kind == AssetKind::Video {
            return None;
        }
        ImageReader::new(Cursor::new(buf))
            .with_guessed_format()
            .ok()?
            .decode()
            .ok()
    } else {
        None
    }
}

fn decode_job(job: &DecodeJob) -> Option<DecodeResult> {
    let img = if job.kind == AssetKind::Video {
        if let Some(ref tp) = job.thumb_path {
            if tp.exists() {
                ImageReader::open(tp)
                    .ok()?
                    .with_guessed_format()
                    .ok()?
                    .decode()
                    .ok()?
            } else if let Some(ref dp) = job.disk_path {
                extract_video_frame_ffmpeg(dp, job.video_thumb_sec)?
            } else {
                return None;
            }
        } else if let Some(ref dp) = job.disk_path {
            extract_video_frame_ffmpeg(dp, job.video_thumb_sec)?
        } else {
            return None;
        }
    } else if let Some(ref path) = job.disk_path {
        ImageReader::open(path)
            .ok()?
            .with_guessed_format()
            .ok()?
            .decode()
            .ok()?
    } else if let (Some(ref arch_path), Some(ref entry_name)) =
        (&job.archive_path, &job.archive_entry)
    {
        let file = File::open(arch_path).ok()?;
        let mut zip = ZipArchive::new(file).ok()?;
        let mut entry = zip.by_name(entry_name).ok()?;
        let mut buf = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut buf).ok()?;
        ImageReader::new(Cursor::new(buf))
            .with_guessed_format()
            .ok()?
            .decode()
            .ok()?
    } else {
        return None;
    };

    let max_side = job.tier.max_side();
    let resized = if img.width().max(img.height()) > max_side {
        let filter = match job.tier {
            Tier::Thumb | Tier::Mid => FilterType::Triangle,
            Tier::High => FilterType::CatmullRom,
        };
        img.resize(max_side, max_side, filter)
    } else {
        img
    };

    let mut rgba_img = resized.to_rgba8();
    if job.filter != ValueFilter::None {
        for px in rgba_img.chunks_exact_mut(4) {
            let [r, g, b] = job.filter.apply_rgb(px[0], px[1], px[2]);
            px[0] = r;
            px[1] = g;
            px[2] = b;
        }
    }
    let width = rgba_img.width() as usize;
    let height = rgba_img.height() as usize;
    Some(DecodeResult {
        asset_id: job.asset_id,
        tier: job.tier,
        filter: job.filter,
        width,
        height,
        rgba: rgba_img.into_raw(),
    })
}

/// Optional portable `ffmpeg` lookup: checks beside the executable first, then PATH.
pub fn find_ffmpeg() -> Option<PathBuf> {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let local_win = dir.join("ffmpeg.exe");
            if local_win.exists() {
                return Some(local_win);
            }
            let local_unix = dir.join("ffmpeg");
            if local_unix.exists() {
                return Some(local_unix);
            }
        }
    }
    let probe = Command::new("ffmpeg").arg("-version").output();
    if probe.map(|o| o.status.success()).unwrap_or(false) {
        Some(PathBuf::from("ffmpeg"))
    } else {
        None
    }
}

pub fn extract_video_frame_ffmpeg(video_path: &Path, sec: f32) -> Option<DynamicImage> {
    let ffmpeg = find_ffmpeg()?;
    let tmp = std::env::temp_dir().join(format!(
        "refdesk_vthumb_{}_{}.jpg",
        std::process::id(),
        (sec * 100.0) as u64
    ));
    let status = Command::new(ffmpeg)
        .args([
            "-y",
            "-ss",
            &format!("{:.2}", sec.max(0.0)),
            "-i",
        ])
        .arg(video_path)
        .args(["-frames:v", "1", "-vf", "scale=640:-2", "-q:v", "4"])
        .arg(&tmp)
        .output()
        .ok()?
        .status;
    if !status.success() || !tmp.exists() {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    let img = ImageReader::open(&tmp)
        .ok()?
        .with_guessed_format()
        .ok()?
        .decode()
        .ok();
    let _ = std::fs::remove_file(&tmp);
    img
}

pub fn read_image_dimensions(path: &Path) -> Option<(u32, u32)> {
    image::image_dimensions(path).ok()
}

pub fn is_supported_image(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "tif" | "tiff")
    )
}

pub fn is_supported_video(path: &Path) -> bool {
    matches!(
        path.extension()
            .and_then(|s| s.to_str())
            .map(|s| s.to_ascii_lowercase())
            .as_deref(),
        Some("mp4" | "mkv" | "webm" | "mov" | "avi" | "wmv" | "m4v")
    )
}
