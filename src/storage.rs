use crate::model::{AssetMeta, Camera, CanvasItem, GroupInfo, Tab};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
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
    width: u32,
    height: u32,
    entry: String,
}

/// Streams a board to a `.rdesk` ZIP archive without base64 encoding.
/// Images are stored raw (`CompressionMethod::Stored`) for fast save & low RAM.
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
            .unwrap_or("png")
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
            let arch = open_archives
                .entry(arch_path.clone())
                .or_insert_with(|| {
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
                    width: meta.width,
                    height: meta.height,
                    entry: entry_name,
                },
            );
        }
    }

    let board = BoardFile {
        version: 1,
        camera: tab.camera,
        groups: tab.groups.clone(),
        items: tab.items.clone(),
        assets: records,
    };

    let json_opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    zip.start_file("board.json", json_opts)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;
    let json = serde_json::to_vec(&board)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    zip.write_all(&json)?;
    zip.finish()
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?;

    // Release open handles before replacing target file (important on Windows)
    drop(open_archives);

    if out_path.exists() {
        let _ = std::fs::remove_file(out_path);
    }
    std::fs::rename(&tmp_path, out_path)?;

    // Re-point assets inside the saved tab to the newly saved archive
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

/// Loads ONLY `board.json` metadata from a `.rdesk` archive.
/// Images are decoded lazily on demand as they enter the viewport.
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
    tab.groups = board.groups;
    tab.items = board.items;

    let arch_path = path.to_path_buf();
    for (id, rec) in board.assets {
        tab.assets.insert(
            id,
            AssetMeta {
                id: rec.id,
                name: rec.name,
                width: rec.width,
                height: rec.height,
                disk_path: None,
                archive_path: Some(arch_path.clone()),
                archive_entry: Some(rec.entry),
            },
        );
    }

    Ok(tab)
}
