# RefDesk Native (Rust + egui/eframe)

Rewrite native dari **RefDesk beta 2.5** yang dirancang agar pemakaian RAM mendekati **PureRef** (puluhan MB saat *idle*, dan tetap terkendali meski memuat ribuan gambar).

## Kenapa jauh lebih hemat RAM dibanding Tauri/Web?

1. **Tanpa browser engine (WebView2 / Chromium)** — langsung menggunakan OpenGL (`glow`) + `egui`.
2. **Aset berbasis disk (*disk-backed*)** — gambar asli tidak ditumpuk di RAM sebagai `Blob` / base64. Untuk 5.000 gambar, metadata papan hanya memakai ~1–2 MB RAM.
3. **2-Tier Lazy Texture Cache + LRU Budget** — hanya gambar yang *terlihat di layar* yang di-decode di background thread (`rayon`).
   - Zoom jauh: hanya memuat thumbnail kecil (`<= 256px`).
   - Zoom dekat: memuat resolusi tinggi (`<= 2048px`).
   - Saat melewati batas cache (default **384 MB**, bisa diubah 128–1024 MB di menu), tekstur yang sudah keluar dari layar otomatis dibuang.
4. **Multi-tab dalam 1 proses & 1 konteks GPU** — tidak ada lagi duplikasi `iframe` dan konteks WebGL per tab.
5. **Format simpan `.rdesk` (ZIP biner)** — menyimpan `board.json` + byte gambar mentah (mode `Stored`), tanpa lonjakan RAM `JSON.parse` / base64.

## Fitur Utama

- Drag & drop banyak gambar atau **folder** langsung ke kanvas
- Multi-tab (`Ctrl+T`, `Ctrl+W`), semua berbagi 1 LRU texture cache
- Pan (`Middle-drag`, `Space+drag`, atau mode Geser) & Zoom ke kursor (`Scroll`)
- Box selection, drag move, proportional scale handle di pojok kanan bawah
- Rotate 90° (`R` / `Shift+R`), Flip H/V (`Alt+H` / `Alt+V`), Duplikat (`Ctrl+D`), Hapus (`Del`)
- Sticky Note (tambah, edit teks, ubah warna & ukuran font)
- Grup (`Ctrl+G` / Lepas grup / nama & warna grup)
- Undo / Redo (`Ctrl+Z` / `Ctrl+Y`) berbasis metadata (sangat ringan)
- Tata ulang (*Tidy*): Rows, Justified Rows, Columns
- Always on Top / Pin jendela (`Pin`)
- Mode Abu-abu (`G`), toggle titik grid, ubah warna latar kanvas
- Simpan/Buka format `.rdesk` (ZIP)
- HUD pemakaian memori tekstur live + tombol **Purge Cache**

## Cara Build di GitHub Actions

1. Extract isi zip ini ke repository GitHub baru.
2. Push ke branch `main`.
3. Buka tab **Actions** → pilih workflow **Build RefDesk Native**.
4. Setelah selesai, download artifact `refdesk-native-windows`, `refdesk-native-linux`, atau `refdesk-native-macos`.

## Cara Build Lokal

```bash
cargo build --release
```

Binary akan tersedia di `target/release/refdesk-native` (atau `.exe` di Windows).
