use crate::cache::load_dynamic_image;
use crate::model::{
    AssetKind, AssetMeta, CanvasItem, DupKeep, DupMode, PerspectiveGuide, Tab, TidyMode,
    TidyOrder, VP_COLORS,
};
use egui::{pos2, Color32, Painter, Pos2, Rect, Stroke};
use image::imageops::FilterType;
use rayon::prelude::*;
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read};
use zip::ZipArchive;

#[derive(Clone, Debug)]
pub struct PaletteSwatch {
    pub rgb: [u8; 3],
    pub hex: String,
    pub pct: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct ColorStats {
    pub lum: f32,
    pub hue: f32,
    pub chroma: f32,
}

fn is_bg_rgb(r: f32, g: f32, b: f32) -> bool {
    let mx = r.max(g).max(b);
    let mn = r.min(g).min(b);
    let sat = mx - mn;
    (mx > 236.0 && sat < 18.0) || (mx < 20.0 && sat < 16.0)
}

/// Extracts dominant colors from up to 40 selected images using fast 48×48 RGB quantization.
pub fn extract_palette(
    assets: &[AssetMeta],
    max_colors: usize,
    ignore_bg: bool,
) -> Vec<PaletteSwatch> {
    let mut hist: HashMap<u16, [u64; 4]> = HashMap::new();
    for meta in assets.iter().take(40) {
        if meta.kind != AssetKind::Image && meta.thumb_path.is_none() {
            continue;
        }
        let Some(img) = load_dynamic_image(meta) else {
            continue;
        };
        let small = img.resize_exact(48, 48, FilterType::Triangle).to_rgba8();
        for px in small.pixels() {
            if px[3] < 128 {
                continue;
            }
            let r = px[0] as u64;
            let g = px[1] as u64;
            let b = px[2] as u64;
            let key = (((r >> 4) << 8) | ((g >> 4) << 4) | (b >> 4)) as u16;
            let e = hist.entry(key).or_insert([0; 4]);
            e[0] += 1;
            e[1] += r;
            e[2] += g;
            e[3] += b;
        }
    }
    if hist.is_empty() {
        return Vec::new();
    }

    let mut raw: Vec<[u64; 4]> = hist.into_values().collect();
    if ignore_bg {
        let filtered: Vec<[u64; 4]> = raw
            .iter()
            .copied()
            .filter(|e| {
                let n = e[0].max(1) as f32;
                !is_bg_rgb(e[1] as f32 / n, e[2] as f32 / n, e[3] as f32 / n)
            })
            .collect();
        if !filtered.is_empty() {
            raw = filtered;
        }
    }

    raw.sort_by(|a, b| b[0].cmp(&a[0]));
    let dist = if max_colors >= 16 {
        20.0f32
    } else if max_colors >= 12 {
        26.0
    } else if max_colors >= 8 {
        34.0
    } else {
        42.0
    };

    let mut clusters: Vec<[u64; 4]> = Vec::new();
    for e in raw {
        let en = e[0].max(1) as f32;
        let er = e[1] as f32 / en;
        let eg = e[2] as f32 / en;
        let eb = e[3] as f32 / en;
        if let Some(c) = clusters.iter_mut().find(|q| {
            let qn = q[0].max(1) as f32;
            let dr = q[1] as f32 / qn - er;
            let dg = q[2] as f32 / qn - eg;
            let db = q[3] as f32 / qn - eb;
            (dr * dr + dg * dg + db * db).sqrt() < dist
        }) {
            c[0] += e[0];
            c[1] += e[1];
            c[2] += e[2];
            c[3] += e[3];
        } else if clusters.len() < max_colors {
            clusters.push(e);
        }
    }

    clusters.sort_by(|a, b| b[0].cmp(&a[0]));
    let total: u64 = clusters.iter().map(|e| e[0]).sum::<u64>().max(1);

    clusters
        .into_iter()
        .map(|e| {
            let n = e[0].max(1) as f32;
            let r = (e[1] as f32 / n).round().clamp(0.0, 255.0) as u8;
            let g = (e[2] as f32 / n).round().clamp(0.0, 255.0) as u8;
            let b = (e[3] as f32 / n).round().clamp(0.0, 255.0) as u8;
            PaletteSwatch {
                rgb: [r, g, b],
                hex: format!("#{:02X}{:02X}{:02X}", r, g, b),
                pct: ((e[0] as f32 / total as f32) * 100.0).round().max(1.0) as u32,
            }
        })
        .collect()
}

pub fn compute_color_stats(meta: &AssetMeta) -> ColorStats {
    let Some(img) = load_dynamic_image(meta) else {
        return ColorStats {
            lum: 128.0,
            hue: 0.0,
            chroma: 0.0,
        };
    };
    let s = img.resize_exact(8, 8, FilterType::Triangle).to_rgba8();
    let (mut sr, mut sg, mut sb, mut vx, mut vy, mut sw) = (0.0f32, 0.0, 0.0, 0.0, 0.0, 0.0);
    for px in s.pixels() {
        let r = px[0] as f32;
        let g = px[1] as f32;
        let b = px[2] as f32;
        let mx = r.max(g).max(b);
        let dl = mx - r.min(g).min(b);
        sr += r;
        sg += g;
        sb += b;
        if dl > 0.0 {
            let h = if (mx - r).abs() < 0.01 {
                ((g - b) / dl).rem_euclid(6.0)
            } else if (mx - g).abs() < 0.01 {
                (b - r) / dl + 2.0
            } else {
                (r - g) / dl + 4.0
            } * std::f32::consts::FRAC_PI_3;
            vx += dl * h.cos();
            vy += dl * h.sin();
            sw += dl;
        }
    }
    ColorStats {
        lum: (0.299 * sr + 0.587 * sg + 0.114 * sb) / 64.0,
        hue: (vy.atan2(vx).to_degrees() + 360.0).rem_euclid(360.0),
        chroma: sw / 64.0,
    }
}

fn asset_sha1(meta: &AssetMeta) -> Option<String> {
    let mut hasher = Sha1::new();
    let mut buf = [0u8; 65536];
    if let Some(ref p) = meta.disk_path {
        let mut f = File::open(p).ok()?;
        loop {
            let n = f.read(&mut buf).ok()?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
    } else if let (Some(ref arch_path), Some(ref entry_name)) =
        (&meta.archive_path, &meta.archive_entry)
    {
        let f = File::open(arch_path).ok()?;
        let mut zip = ZipArchive::new(BufReader::new(f)).ok()?;
        let mut src = zip.by_name(entry_name).ok()?;
        loop {
            let n = src.read(&mut buf).ok()?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
    } else {
        return None;
    }
    let out = hasher.finalize();
    Some(out.iter().map(|b| format!("{:02x}", b)).collect())
}

fn asset_dhash(meta: &AssetMeta) -> Option<u64> {
    let img = load_dynamic_image(meta)?;
    let small = img.resize_exact(9, 8, FilterType::Triangle).to_rgba8();
    let mut lum = [0.0f32; 72];
    for (i, px) in small.pixels().enumerate() {
        lum[i] = 0.299 * px[0] as f32 + 0.587 * px[1] as f32 + 0.114 * px[2] as f32;
    }
    let mut hash = 0u64;
    for r in 0..8 {
        for c in 0..8 {
            hash <<= 1;
            if lum[r * 9 + c] > lum[r * 9 + c + 1] {
                hash |= 1;
            }
        }
    }
    Some(hash)
}

#[derive(Clone, Debug)]
pub struct DupScanResult {
    pub sets: usize,
    pub extra_item_ids: Vec<u64>,
}

/// Fast parallel duplicate finder (Exact SHA-1 or Perceptual 64-bit dHash).
pub fn scan_duplicates(
    items: Vec<(u64, u64, usize, bool)>, // (item_id, asset_id, z_idx, has_group)
    assets: HashMap<u64, AssetMeta>,
    mode: DupMode,
    keep: DupKeep,
    threshold: u32,
) -> DupScanResult {
    let mut by_asset: HashMap<u64, Vec<(u64, usize, bool)>> = HashMap::new();
    for (item_id, asset_id, z_idx, has_group) in items {
        by_asset
            .entry(asset_id)
            .or_default()
            .push((item_id, z_idx, has_group));
    }

    let unique_aids: Vec<u64> = by_asset.keys().copied().collect();
    let mut group_key: HashMap<u64, String> = HashMap::new();

    match mode {
        DupMode::Exact => {
            let hashes: Vec<(u64, Option<String>)> = unique_aids
                .par_iter()
                .map(|&aid| {
                    let h = assets.get(&aid).and_then(asset_sha1);
                    (aid, h)
                })
                .collect();
            for (aid, h) in hashes {
                if let Some(sha) = h {
                    group_key.insert(aid, sha);
                } else {
                    group_key.insert(aid, format!("u_{}", aid));
                }
            }
        }
        DupMode::Similar => {
            let dhashes: Vec<(u64, Option<u64>, f32)> = unique_aids
                .par_iter()
                .map(|&aid| {
                    let meta = assets.get(&aid);
                    let h = meta.and_then(asset_dhash);
                    let ratio = meta
                        .map(|m| m.width as f32 / m.height.max(1) as f32)
                        .unwrap_or(1.0);
                    (aid, h, ratio)
                })
                .collect();

            let n = dhashes.len();
            let mut parent: Vec<usize> = (0..n).collect();
            let find = |par: &mut [usize], mut x: usize| {
                while par[x] != x {
                    par[x] = par[par[x]];
                    x = par[x];
                }
                x
            };

            let valid: Vec<bool> = dhashes
                .iter()
                .map(|(_, h, _)| {
                    if let Some(bits) = h {
                        let p = bits.count_ones();
                        (6..=58).contains(&p)
                    } else {
                        false
                    }
                })
                .collect();

            for a in 0..n {
                if !valid[a] {
                    continue;
                }
                let ha = dhashes[a].1.unwrap();
                let ra = dhashes[a].2;
                for b in (a + 1)..n {
                    if !valid[b] {
                        continue;
                    }
                    let rb = dhashes[b].2;
                    if (ra - rb).abs() > 0.04 * ra {
                        continue;
                    }
                    let hb = dhashes[b].1.unwrap();
                    if (ha ^ hb).count_ones() <= threshold {
                        let fa = find(&mut parent, a);
                        let fb = find(&mut parent, b);
                        parent[fa] = fb;
                    }
                }
            }

            for (idx, (aid, _, _)) in dhashes.into_iter().enumerate() {
                if valid[idx] {
                    let root = find(&mut parent, idx);
                    group_key.insert(aid, format!("c_{}", root));
                } else {
                    group_key.insert(aid, format!("u_{}", aid));
                }
            }
        }
    }

    let mut clusters: HashMap<String, Vec<(u64, u64, usize, bool)>> = HashMap::new();
    for (aid, list) in by_asset {
        let key = group_key
            .get(&aid)
            .cloned()
            .unwrap_or_else(|| format!("u_{}", aid));
        let entry = clusters.entry(key).or_default();
        for (item_id, z_idx, has_group) in list {
            entry.push((item_id, aid, z_idx, has_group));
        }
    }

    let mut sets = 0usize;
    let mut extra_item_ids = Vec::new();
    for (_, mut list) in clusters {
        if list.len() < 2 {
            continue;
        }
        sets += 1;
        let px_area = |aid: u64| {
            assets
                .get(&aid)
                .map(|m| m.width as u64 * m.height as u64)
                .unwrap_or(0)
        };
        match keep {
            DupKeep::First => list.sort_by_key(|x| x.2),
            DupKeep::Last => list.sort_by(|a, b| b.2.cmp(&a.2)),
            DupKeep::BestRes => list.sort_by(|a, b| {
                b.3.cmp(&a.3)
                    .then_with(|| px_area(b.1).cmp(&px_area(a.1)))
                    .then_with(|| a.2.cmp(&b.2))
            }),
        }
        for row in list.into_iter().skip(1) {
            extra_item_ids.push(row.0);
        }
    }

    DupScanResult {
        sets,
        extra_item_ids,
    }
}

/// Applies Tidy layout with full sorting modes from RefDesk beta 2.5.
pub fn apply_tidy_layout(
    tab: &mut Tab,
    mode: TidyMode,
    order: TidyOrder,
    gap: f32,
    width_mult: f32,
) {
    let mut indices: Vec<usize> = if tab.selected.len() >= 2 {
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

    match order {
        TidyOrder::Inserted => {}
        TidyOrder::Name => {
            indices.sort_by(|&a, &b| {
                let na = tab.items[a]
                    .asset_id()
                    .and_then(|id| tab.assets.get(&id))
                    .map(|m| m.name.to_lowercase())
                    .unwrap_or_default();
                let nb = tab.items[b]
                    .asset_id()
                    .and_then(|id| tab.assets.get(&id))
                    .map(|m| m.name.to_lowercase())
                    .unwrap_or_default();
                na.cmp(&nb)
            });
        }
        TidyOrder::Position => {
            let mut ys: Vec<f32> = indices.iter().map(|&i| tab.items[i].h).collect();
            ys.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let med_h = ys[ys.len() / 2].max(20.0);
            indices.sort_by(|&a, &b| {
                let ya = tab.items[a].y + tab.items[a].h * 0.5;
                let yb = tab.items[b].y + tab.items[b].h * 0.5;
                let ra = (ya / (med_h * 0.6)).floor() as i32;
                let rb = (yb / (med_h * 0.6)).floor() as i32;
                ra.cmp(&rb).then_with(|| {
                    tab.items[a]
                        .x
                        .partial_cmp(&tab.items[b].x)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
            });
        }
        TidyOrder::Luminance | TidyOrder::Hue => {
            let stats: HashMap<usize, ColorStats> = indices
                .par_iter()
                .map(|&idx| {
                    let st = tab.items[idx]
                        .asset_id()
                        .and_then(|id| tab.assets.get(&id))
                        .map(compute_color_stats)
                        .unwrap_or(ColorStats {
                            lum: 128.0,
                            hue: 0.0,
                            chroma: 0.0,
                        });
                    (idx, st)
                })
                .collect();
            if order == TidyOrder::Luminance {
                indices.sort_by(|a, b| {
                    stats[a]
                        .lum
                        .partial_cmp(&stats[b].lum)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
            } else {
                indices.sort_by(|a, b| {
                    let sa = stats[a];
                    let sb = stats[b];
                    let ga = sa.chroma < 8.0;
                    let gb = sb.chroma < 8.0;
                    ga.cmp(&gb).then_with(|| {
                        if ga {
                            sa.lum
                                .partial_cmp(&sb.lum)
                                .unwrap_or(std::cmp::Ordering::Equal)
                        } else {
                            sa.hue
                                .partial_cmp(&sb.hue)
                                .unwrap_or(std::cmp::Ordering::Equal)
                        }
                    })
                });
            }
        }
        TidyOrder::Random => {
            let mut seed = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos() as u64 ^ d.as_secs())
                .unwrap_or(12345);
            for i in (1..indices.len()).rev() {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let j = (seed as usize) % (i + 1);
                indices.swap(i, j);
            }
        }
    }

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
    let target_w = ((total_area * 1.5).sqrt() * width_mult).max(160.0);

    match mode {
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
            let flush = |tab: &mut Tab,
                         row: &mut Vec<(usize, f32)>,
                         sum_ar: f32,
                         y: &mut f32,
                         last: bool| {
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
}

/// Renders clipped 1–4 point perspective guides onto an item rect.
pub fn draw_perspective_guide(
    painter: &Painter,
    rect: Rect,
    pf: &PerspectiveGuide,
    show_handles: bool,
) {
    if rect.width() < 12.0 || rect.height() < 12.0 {
        return;
    }
    let clipped = painter.with_clip_rect(rect);
    let diag = (rect.width().powi(2) + rect.height().powi(2)).sqrt() * 2.5;
    let pts: Vec<Pos2> = pf
        .vps
        .iter()
        .map(|v| pos2(rect.min.x + v.u * rect.width(), rect.min.y + v.v * rect.height()))
        .collect();
    let alpha = (pf.opacity.clamp(0.15, 1.0) * 255.0) as u8;
    let h_col = Color32::from_rgba_unmultiplied(255, 107, 107, alpha.saturating_add(40).min(255));

    if pf.mode == 1 {
        if let Some(&p0) = pts.first() {
            clipped.line_segment(
                [pos2(rect.min.x, p0.y), pos2(rect.max.x, p0.y)],
                Stroke::new(1.2, h_col),
            );
        }
    } else if pts.len() >= 2 {
        let a = pts[0];
        let b = pts[1];
        let ang = (b.y - a.y).atan2(b.x - a.x);
        let (ux, uy) = (ang.cos(), ang.sin());
        clipped.line_segment(
            [
                pos2(a.x - ux * diag, a.y - uy * diag),
                pos2(a.x + ux * diag, a.y + uy * diag),
            ],
            Stroke::new(1.2, h_col),
        );
    }

    if pf.mode == 4 && pts.len() == 4 {
        let (l, r, t, b) = (pts[0], pts[1], pts[2], pts[3]);
        let mx = (l.x + r.x + t.x + b.x) * 0.25;
        let my = (l.y + r.y + t.y + b.y) * 0.25;
        let steps = ((pf.rays as f32 * 0.5).round() as i32).max(4);
        let c0 = Color32::from_rgba_unmultiplied(VP_COLORS[0][0], VP_COLORS[0][1], VP_COLORS[0][2], alpha);
        let c1 = Color32::from_rgba_unmultiplied(VP_COLORS[1][0], VP_COLORS[1][1], VP_COLORS[1][2], alpha);
        for i in -steps..=steps {
            let tt = i as f32 / steps as f32;
            draw_quad_curve(&clipped, l, pos2(mx + (t.x - mx) * tt * 1.6, my + (t.y - my) * tt * 1.6), r, c0);
            draw_quad_curve(&clipped, t, pos2(mx + (l.x - mx) * tt * 1.6, my + (l.y - my) * tt * 1.6), b, c1);
            if i > 0 {
                draw_quad_curve(&clipped, l, pos2(mx + (b.x - mx) * tt * 1.6, my + (b.y - my) * tt * 1.6), r, c0);
                draw_quad_curve(&clipped, t, pos2(mx + (r.x - mx) * tt * 1.6, my + (r.y - my) * tt * 1.6), b, c1);
            }
        }
    } else {
        let rays = pf.rays.clamp(4, 36);
        for (k, &pt) in pts.iter().enumerate() {
            let col = VP_COLORS[k % VP_COLORS.len()];
            let stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(col[0], col[1], col[2], alpha));
            for j in 0..rays {
                let ang = (j as f32 / rays as f32) * std::f32::consts::TAU;
                clipped.line_segment(
                    [pt, pos2(pt.x + ang.cos() * diag, pt.y + ang.sin() * diag)],
                    stroke,
                );
            }
        }
    }

    if show_handles {
        for (k, &pt) in pts.iter().enumerate() {
            let col = VP_COLORS[k % VP_COLORS.len()];
            let fill = Color32::from_rgba_unmultiplied(col[0], col[1], col[2], if pf.locked { 100 } else { 255 });
            painter.circle_filled(pt, 7.0, fill);
            painter.circle_stroke(pt, 7.0, Stroke::new(2.0, Color32::WHITE));
        }
    }
}

fn draw_quad_curve(painter: &Painter, p0: Pos2, p1: Pos2, p2: Pos2, col: Color32) {
    let segs = 16;
    let mut prev = p0;
    for i in 1..=segs {
        let t = i as f32 / segs as f32;
        let inv = 1.0 - t;
        let next = pos2(
            inv * inv * p0.x + 2.0 * inv * t * p1.x + t * t * p2.x,
            inv * inv * p0.y + 2.0 * inv * t * p1.y + t * t * p2.y,
        );
        painter.line_segment([prev, next], Stroke::new(1.0, col));
        prev = next;
    }
}

#[allow(dead_code)]
fn _keep_item_import(_: &CanvasItem) {}
