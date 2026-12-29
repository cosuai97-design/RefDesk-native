use crate::cache::load_dynamic_image;
use crate::model::{
    AssetKind, AssetMeta, Camera, CanvasItem, GroupInfo, ItemKind, PerspectiveGuide,
    PortableConfig, Tab, ValueFilter, VP_COLORS,
};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use image::imageops::{flip_horizontal, flip_vertical, rotate180, rotate270, rotate90, FilterType};
use image::{Rgba, RgbaImage};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

#[derive(Serialize, Deserialize)]
struct BoardFile {
    version: u32,
    camera: Camera,
    groups: HashMap<u64, GroupInfo>,
    items: Vec<CanvasItem>,
    assets: HashMap<u64, AssetRecord>,
}

#[derive(Serialize, Deserialize)]
struct AssetRecord {
    id: u64,
    name: String,
    kind: AssetKind,
    width: u32,
    height: u32,
    entry: String,
    #[serde(default)]
    video_thumb_sec: f32,
}

/// Returns portable config path stored beside the executable.
pub fn portable_config_path() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            return dir.join("refdesk-config.json");
        }
    }
    PathBuf::from("refdesk-config.json")
}

pub fn load_portable_config() -> PortableConfig {
    let path = portable_config_path();
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_portable_config(cfg: &PortableConfig) {
    let path = portable_config_path();
    if let Ok(json) = serde_json::to_string_pretty(cfg) {
        let _ = std::fs::write(path, json);
    }
}

/// Directory for extracted legacy `.refdesk` JSON assets (kept portable next to exe or temp).
pub fn portable_cache_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let p = dir.join("refdesk_cache");
            if std::fs::create_dir_all(&p).is_ok() {
                return p;
            }
        }
    }
    let p = std::env::temp_dir().join("refdesk_native_cache");
    let _ = std::fs::create_dir_all(&p);
    p
}

pub fn save_rdesk(tab: &mut Tab, out_path: &Path) -> io::Result<()> {
    let tmp_path = out_path.with_extension("rdesk.tmp");
    let file = File::create(&tmp_path)?;
    let mut zip = ZipWriter::new(file);

    let used_ids: HashSet<u64> = tab.items.iter().filter_map(|i| i.asset_id()).collect();
    let mut records: HashMap<u64, AssetRecord> = HashMap::new();
    let mut open_archives: HashMap<PathBuf, ZipArchive<BufReader<File>>> = HashMap::new();

    let raw_opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);

    for id in &used_ids {
        let Some(meta) = tab.assets.get(id) else {
            continue;
        };
        let ext = Path::new(&meta.name)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or(if meta.kind == AssetKind::Video {
                "mp4"
            } else {
                "png"
            })
            .to_ascii_lowercase();
        let entry_name = format!("assets/{}.{}", id, ext);

        let copied = if let Some(ref disk_path) = meta.disk_path {
            if let Ok(mut src) = File::open(disk_path) {
                zip.start_file(&entry_name, raw_opts)
                    .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;
                io::copy(&mut src, &mut zip)?;
                true
            } else {
                false
            }
        } else if let (Some(ref arch_path), Some(ref src_entry)) =
            (&meta.archive_path, &meta.archive_entry)
        {
            let arch = open_archives.entry(arch_path.clone()).or_insert_with(|| {
                let f = File::open(arch_path).expect("open source archive");
                ZipArchive::new(BufReader::new(f)).expect("read source archive")
            });
            if let Ok(mut src) = arch.by_name(src_entry) {
                zip.start_file(&entry_name, raw_opts)
                    .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;
                io::copy(&mut src, &mut zip)?;
                true
            } else {
                false
            }
        } else {
            false
        };

        if copied {
            records.insert(
                *id,
                AssetRecord {
                    id: *id,
                    name: meta.name.clone(),
                    kind: meta.kind,
                    width: meta.width,
                    height: meta.height,
                    entry: entry_name,
                    video_thumb_sec: meta.video_thumb_sec,
                },
            );
        }
    }

    let board = BoardFile {
        version: 2,
        camera: tab.camera,
        groups: tab.groups.clone(),
        items: tab.items.clone(),
        assets: records,
    };

    let json_opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file("board.json", json_opts)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;
    let json =
        serde_json::to_vec(&board).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    zip.write_all(&json)?;
    zip.finish()
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;

    drop(open_archives);

    if out_path.exists() {
        let _ = std::fs::remove_file(out_path);
    }
    std::fs::rename(&tmp_path, out_path)?;

    let saved_path = out_path.to_path_buf();
    for (id, rec) in board.assets {
        if let Some(meta) = tab.assets.get_mut(&id) {
            meta.archive_path = Some(saved_path.clone());
            meta.archive_entry = Some(rec.entry);
            meta.disk_path = None;
        }
    }
    tab.file_path = Some(saved_path);
    tab.dirty = false;
    Ok(())
}

pub fn load_rdesk(path: &Path) -> io::Result<Tab> {
    let file = File::open(path)?;
    let mut zip = ZipArchive::new(BufReader::new(file))
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut entry = zip
        .by_name("board.json")
        .map_err(|e| io::Error::new(io::ErrorKind::NotFound, e))?;
    let mut buf = Vec::new();
    entry.read_to_end(&mut buf)?;

    let board: BoardFile = serde_json::from_slice(&buf)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    let tab_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Board")
        .to_string();

    let mut tab = Tab::new(tab_name);
    tab.file_path = Some(path.to_path_buf());
    tab.camera = board.camera;
    tab.mirror_camera = board.camera;
    tab.groups = board.groups;
    tab.items = board.items;

    let arch_path = path.to_path_buf();
    for (id, rec) in board.assets {
        tab.assets.insert(
            id,
            AssetMeta {
                id: rec.id,
                name: rec.name,
                kind: rec.kind,
                width: rec.width,
                height: rec.height,
                disk_path: None,
                archive_path: Some(arch_path.clone()),
                archive_entry: Some(rec.entry),
                thumb_path: None,
                video_thumb_sec: rec.video_thumb_sec,
            },
        );
    }

    Ok(tab)
}

/// Imports legacy RefDesk beta 2.5 JSON / `.refdesk` files (with base64 data URLs)
/// by extracting assets to a disk cache folder so RAM stays low afterward.
pub fn import_legacy_json(path: &Path, start_id: u64) -> io::Result<(Tab, u64)> {
    let raw = std::fs::read_to_string(path)?;
    let root: Value = serde_json::from_str(&raw)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    let tab_name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("Legacy")
        .to_string();
    let mut tab = Tab::new(tab_name);

    let mut next_id = start_id;
    let mut alloc = || {
        let v = next_id;
        next_id += 1;
        v
    };

    let extract_dir = portable_cache_dir().join(format!(
        "legacy_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    ));
    let _ = std::fs::create_dir_all(&extract_dir);

    let mut group_map: HashMap<String, u64> = HashMap::new();
    if let Some(groups) = root.get("groups").and_then(|g| g.as_object()) {
        for (old_gid, gv) in groups {
            let gid = alloc();
            let name = gv
                .get("n")
                .and_then(|v| v.as_str())
                .unwrap_or("Grup")
                .to_string();
            let color = gv
                .get("c")
                .and_then(|v| v.as_str())
                .and_then(parse_hex_rgb)
                .unwrap_or([43, 47, 58]);
            tab.groups.insert(gid, GroupInfo { id: gid, name, color });
            group_map.insert(old_gid.clone(), gid);
        }
    }

    let mut asset_map: HashMap<String, u64> = HashMap::new();
    if let Some(assets) = root.get("assets").and_then(|a| a.as_object()) {
        for (old_aid, av) in assets {
            let Some(data_url) = av.get("d").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some((mime, bytes)) = decode_data_url(data_url) else {
                continue;
            };
            let is_vid = av.get("t").and_then(|v| v.as_str()) == Some("v");
            let name = av
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("file")
                .to_string();
            let ext = mime
                .split('/')
                .nth(1)
                .unwrap_or(if is_vid { "mp4" } else { "png" })
                .replace("jpeg", "jpg");
            let aid = alloc();
            let out_file = extract_dir.join(format!("{}.{}", aid, ext));
            if std::fs::write(&out_file, bytes).is_err() {
                continue;
            }
            let width = av.get("w").and_then(|v| v.as_u64()).unwrap_or(300) as u32;
            let height = av.get("h").and_then(|v| v.as_u64()).unwrap_or(300) as u32;
            tab.assets.insert(
                aid,
                AssetMeta {
                    id: aid,
                    name,
                    kind: if is_vid {
                        AssetKind::Video
                    } else {
                        AssetKind::Image
                    },
                    width,
                    height,
                    disk_path: Some(out_file),
                    archive_path: None,
                    archive_entry: None,
                    thumb_path: None,
                    video_thumb_sec: 0.5,
                },
            );
            asset_map.insert(old_aid.clone(), aid);
        }
    }

    if let Some(items) = root.get("items").and_then(|i| i.as_array()) {
        for iv in items {
            let x = iv.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
            let y = iv.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
            let w = iv.get("w").and_then(|v| v.as_f64()).unwrap_or(100.0) as f32;
            let h = iv.get("h").and_then(|v| v.as_f64()).unwrap_or(100.0) as f32;
            let rot_deg = iv.get("rot").and_then(|v| v.as_i64()).unwrap_or(0) as i32;
            let flip_h = iv.get("fx").and_then(|v| v.as_bool()).unwrap_or(false);
            let flip_v = iv.get("fy").and_then(|v| v.as_bool()).unwrap_or(false);
            let group_id = iv
                .get("g")
                .and_then(|v| v.as_str())
                .and_then(|s| group_map.get(s).copied());

            let pf = iv.get("pf").and_then(|pv| {
                let mode = pv.get("m").and_then(|v| v.as_u64())? as u8;
                let vps_arr = pv.get("vps").and_then(|v| v.as_array())?;
                let vps = vps_arr
                    .iter()
                    .map(|p| crate::model::VpPoint {
                        u: p.get("u").and_then(|v| v.as_f64()).unwrap_or(0.5) as f32,
                        v: p.get("v").and_then(|v| v.as_f64()).unwrap_or(0.5) as f32,
                    })
                    .collect();
                Some(PerspectiveGuide {
                    mode: mode.clamp(1, 4),
                    vps,
                    rays: pv.get("r").and_then(|v| v.as_u64()).unwrap_or(12) as u32,
                    opacity: pv.get("o").and_then(|v| v.as_f64()).unwrap_or(0.72) as f32,
                    locked: pv.get("lk").and_then(|v| v.as_bool()).unwrap_or(false),
                })
            });

            if let Some(note_text) = iv.get("nt").and_then(|v| v.as_str()) {
                let color = iv
                    .get("nc")
                    .and_then(|v| v.as_str())
                    .and_then(parse_hex_rgb)
                    .unwrap_or([255, 226, 122]);
                let font_size = iv.get("fs").and_then(|v| v.as_f64()).unwrap_or(18.0) as f32;
                tab.items.push(CanvasItem {
                    id: alloc(),
                    x,
                    y,
                    w,
                    h,
                    rot_deg,
                    flip_h,
                    flip_v,
                    group_id,
                    pf: None,
                    kind: ItemKind::Note {
                        text: note_text.to_string(),
                        color,
                        font_size,
                    },
                });
            } else if let Some(old_aid) = iv.get("a").and_then(|v| v.as_str()) {
                if let Some(&asset_id) = asset_map.get(old_aid) {
                    tab.items.push(CanvasItem {
                        id: alloc(),
                        x,
                        y,
                        w,
                        h,
                        rot_deg,
                        flip_h,
                        flip_v,
                        group_id,
                        pf,
                        kind: ItemKind::Media { asset_id },
                    });
                }
            }
        }
    }

    if let Some(vv) = root.get("view") {
        let z = vv.get("z").and_then(|v| v.as_f64()).unwrap_or(1.0) as f32;
        let x = vv.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
        let y = vv.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
        if z > 0.0 {
            tab.camera = Camera { x, y, zoom: z };
            tab.mirror_camera = tab.camera;
        }
    }

    tab.dirty = true;
    Ok((tab, next_id))
}

fn parse_hex_rgb(s: &str) -> Option<[u8; 3]> {
    let h = s.strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&h[0..2], 16).ok()?;
    let g = u8::from_str_radix(&h[2..4], 16).ok()?;
    let b = u8::from_str_radix(&h[4..6], 16).ok()?;
    Some([r, g, b])
}

fn decode_data_url(url: &str) -> Option<(String, Vec<u8>)> {
    let rest = url.strip_prefix("data:")?;
    let (meta, b64) = rest.split_once(',')?;
    let mime = meta.split(';').next().unwrap_or("image/png").to_string();
    let bytes = B64.decode(b64.trim()).ok()?;
    Some((mime, bytes))
}

/// Exports original file bytes of a media asset to a target destination path.
pub fn export_original_asset(meta: &AssetMeta, out_path: &Path) -> io::Result<()> {
    if let Some(ref disk) = meta.disk_path {
        std::fs::copy(disk, out_path)?;
        Ok(())
    } else if let (Some(ref arch_path), Some(ref entry_name)) =
        (&meta.archive_path, &meta.archive_entry)
    {
        let f = File::open(arch_path)?;
        let mut zip = ZipArchive::new(BufReader::new(f))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let mut src = zip
            .by_name(entry_name)
            .map_err(|e| io::Error::new(io::ErrorKind::NotFound, e))?;
        let mut dst = File::create(out_path)?;
        io::copy(&mut src, &mut dst)?;
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Asset source missing",
        ))
    }
}

/// Opens a file with the OS default application (e.g., playing a video natively).
pub fn open_with_os(path: &Path) {
    #[cfg(target_os = "windows")]
    let _ = Command::new("cmd").args(["/C", "start", ""]).arg(path).spawn();
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = Command::new("xdg-open").arg(path).spawn();
}

/// Reveals a file inside the OS file manager (Windows Explorer / Finder / etc.).
pub fn reveal_in_os(path: &Path) {
    #[cfg(target_os = "windows")]
    let _ = Command::new("explorer").arg(format!("/select,{}", path.display())).spawn();
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").args(["-R"]).arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    if let Some(dir) = path.parent() {
        let _ = Command::new("xdg-open").arg(dir).spawn();
    }
}

/// Exports the selected items (or full board) to a PNG file, including groups,
/// notes, perspective guides, and active Value Filter.
pub fn export_board_png(
    tab: &Tab,
    only_selected: bool,
    bg_color: [u8; 3],
    filter: ValueFilter,
    out_path: &Path,
) -> io::Result<()> {
    let list: Vec<&CanvasItem> = tab
        .items
        .iter()
        .filter(|i| !only_selected || tab.selected.contains(&i.id))
        .collect();
    if list.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "Kanvas kosong"));
    }

    let mut min_x = f32::MAX;
    let mut min_y = f32::MAX;
    let mut max_x = f32::MIN;
    let mut max_y = f32::MIN;
    for it in &list {
        min_x = min_x.min(it.x);
        min_y = min_y.min(it.y);
        max_x = max_x.max(it.x + it.w);
        max_y = max_y.max(it.y + it.h);
    }

    let pad = 40.0f32;
    let bw = (max_x - min_x + pad * 2.0).max(1.0);
    let bh = (max_y - min_y + pad * 2.0).max(1.0);
    let max_side = 4096.0f32;
    let scale = (2.0f32).min(max_side / bw.max(bh));
    let cw = (bw * scale).round().max(1.0) as u32;
    let ch = (bh * scale).round().max(1.0) as u32;

    let mut canvas = RgbaImage::from_pixel(cw, ch, Rgba([bg_color[0], bg_color[1], bg_color[2], 255]));

    // Draw group rectangles
    let mut gboxes: HashMap<u64, (f32, f32, f32, f32)> = HashMap::new();
    for it in &list {
        if let Some(gid) = it.group_id {
            gboxes
                .entry(gid)
                .and_modify(|b| {
                    b.0 = b.0.min(it.x);
                    b.1 = b.1.min(it.y);
                    b.2 = b.2.max(it.x + it.w);
                    b.3 = b.3.max(it.y + it.h);
                })
                .or_insert((it.x, it.y, it.x + it.w, it.y + it.h));
        }
    }
    let gp = 22.0f32;
    for (gid, (x0, y0, x1, y1)) in gboxes {
        let col = tab.groups.get(&gid).map(|g| g.color).unwrap_or([43, 47, 58]);
        let rx0 = (((x0 - gp - min_x + pad) * scale).round() as i32).max(0) as u32;
        let ry0 = (((y0 - gp - min_y + pad) * scale).round() as i32).max(0) as u32;
        let rx1 = (((x1 + gp - min_x + pad) * scale).round() as i32).min(cw as i32).max(0) as u32;
        let ry1 = (((y1 + gp - min_y + pad) * scale).round() as i32).min(ch as i32).max(0) as u32;
        for py in ry0..ry1 {
            for px in rx0..rx1 {
                blend_pixel(&mut canvas, px, py, [col[0], col[1], col[2], 150]);
            }
        }
    }

    // Draw media & notes
    for it in &list {
        let dx = ((it.x - min_x + pad) * scale).round() as i32;
        let dy = ((it.y - min_y + pad) * scale).round() as i32;
        let dw = (it.w * scale).round().max(1.0) as u32;
        let dh = (it.h * scale).round().max(1.0) as u32;

        match &it.kind {
            ItemKind::Note { color, .. } => {
                for py in 0..dh {
                    for px in 0..dw {
                        let tx = dx + px as i32;
                        let ty = dy + py as i32;
                        if tx >= 0 && ty >= 0 && (tx as u32) < cw && (ty as u32) < ch {
                            canvas.put_pixel(tx as u32, ty as u32, Rgba([color[0], color[1], color[2], 255]));
                        }
                    }
                }
            }
            ItemKind::Media { asset_id } => {
                if let Some(meta) = tab.assets.get(asset_id) {
                    if let Some(dyn_img) = load_dynamic_image(meta) {
                        let mut rgba = dyn_img.to_rgba8();
                        let r = ((it.rot_deg % 360) + 360) % 360;
                        if r == 90 {
                            rgba = rotate90(&rgba);
                        } else if r == 180 {
                            rgba = rotate180(&rgba);
                        } else if r == 270 {
                            rgba = rotate270(&rgba);
                        }
                        if it.flip_h {
                            rgba = flip_horizontal(&rgba);
                        }
                        if it.flip_v {
                            rgba = flip_vertical(&rgba);
                        }
                        let resized = image::imageops::resize(&rgba, dw, dh, FilterType::Triangle);
                        for py in 0..dh {
                            for px in 0..dw {
                                let tx = dx + px as i32;
                                let ty = dy + py as i32;
                                if tx >= 0 && ty >= 0 && (tx as u32) < cw && (ty as u32) < ch {
                                    let p = resized.get_pixel(px, py);
                                    blend_pixel(&mut canvas, tx as u32, ty as u32, p.0);
                                }
                            }
                        }
                    }
                }
            }
        }

        // Clipped perspective guide overlay on export
        if let Some(ref pf) = it.pf {
            let x0 = dx.max(0);
            let y0 = dy.max(0);
            let x1 = (dx + dw as i32).min(cw as i32);
            let y1 = (dy + dh as i32).min(ch as i32);
            let fx = dx as f32;
            let fy = dy as f32;
            let fw = dw as f32;
            let fh = dh as f32;
            let diag = (fw * fw + fh * fh).sqrt() * 2.5;
            let pts: Vec<(f32, f32)> = pf.vps.iter().map(|v| (fx + v.u * fw, fy + v.v * fh)).collect();
            let alpha = (pf.opacity.clamp(0.15, 1.0) * 255.0) as u8;
            if pf.mode == 1 {
                if let Some(&(hx, hy)) = pts.first() {
                    let _ = hx;
                    draw_line_clipped(&mut canvas, fx, hy, fx + fw, hy, [255, 107, 107, alpha], x0, y0, x1, y1);
                }
            } else if pts.len() >= 2 {
                let (ax, ay) = pts[0];
                let (bx, by) = pts[1];
                let ang = (by - ay).atan2(bx - ax);
                let (ux, uy) = (ang.cos(), ang.sin());
                draw_line_clipped(
                    &mut canvas,
                    ax - ux * diag,
                    ay - uy * diag,
                    ax + ux * diag,
                    ay + uy * diag,
                    [255, 107, 107, alpha],
                    x0,
                    y0,
                    x1,
                    y1,
                );
            }
            let rays = pf.rays.clamp(4, 36);
            for (k, &(px, py)) in pts.iter().enumerate() {
                let col = VP_COLORS[k % VP_COLORS.len()];
                for j in 0..rays {
                    let ang = (j as f32 / rays as f32) * std::f32::consts::TAU;
                    draw_line_clipped(
                        &mut canvas,
                        px,
                        py,
                        px + ang.cos() * diag,
                        py + ang.sin() * diag,
                        [col[0], col[1], col[2], alpha],
                        x0,
                        y0,
                        x1,
                        y1,
                    );
                }
            }
        }
    }

    if filter != ValueFilter::None {
        for px in canvas.chunks_exact_mut(4) {
            let [r, g, b] = filter.apply_rgb(px[0], px[1], px[2]);
            px[0] = r;
            px[1] = g;
            px[2] = b;
        }
    }

    canvas
        .save(out_path)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e))
}

#[inline]
fn blend_pixel(img: &mut RgbaImage, x: u32, y: u32, src: [u8; 4]) {
    let a = src[3] as f32 / 255.0;
    if a <= 0.0 {
        return;
    }
    let dst = img.get_pixel_mut(x, y);
    dst.0[0] = (src[0] as f32 * a + dst.0[0] as f32 * (1.0 - a)).round() as u8;
    dst.0[1] = (src[1] as f32 * a + dst.0[1] as f32 * (1.0 - a)).round() as u8;
    dst.0[2] = (src[2] as f32 * a + dst.0[2] as f32 * (1.0 - a)).round() as u8;
    dst.0[3] = 255;
}

fn draw_line_clipped(
    img: &mut RgbaImage,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    col: [u8; 4],
    cx0: i32,
    cy0: i32,
    cx1: i32,
    cy1: i32,
) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let steps = dx.abs().max(dy.abs()).ceil().max(1.0) as i32;
    let sx = dx / steps as f32;
    let sy = dy / steps as f32;
    let mut x = x0;
    let mut y = y0;
    for _ in 0..=steps {
        let ix = x.round() as i32;
        let iy = y.round() as i32;
        if ix >= cx0 && ix < cx1 && iy >= cy0 && iy < cy1 {
            blend_pixel(img, ix as u32, iy as u32, col);
        }
        x += sx;
        y += sy;
    }
}
