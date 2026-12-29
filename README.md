# RefDesk Native v0.2 (PC Portable — Full Feature Edition)

Rewrite native **PC Portable** berbasis **Rust (`eframe` + `egui` + OpenGL `glow`)** dari RefDesk beta 2.5. Dirancang untuk pemakaian RAM sangat rendah ala PureRef dengan seluruh fitur utama RefDesk sudah dipindahkan.

## Arsitektur Hemat RAM (ala PureRef)
- **Tanpa WebView2 / Chromium** — langsung OpenGL (`glow`) + `egui`.
- **Disk-backed assets** — gambar/video tidak disimpan sebagai `Blob` / base64 di RAM.
- **3-Tier Lazy Texture Cache + LRU Budget** (`Thumb 256px` / `Mid 768px` / `High 2048px`) — default **384 MB** (bisa diatur 128–1024 MB). Tekstur di luar layar otomatis dibuang.
- **1 GPU Context untuk Multi-Tab & Split-Screen** — tidak ada duplikasi `iframe`/WebGL context.
- **Portable Config** — pengaturan disimpan otomatis ke `refdesk-config.json` di samping `.exe`.

## Daftar Fitur Lengkap
- **Kanvas & Navigasi**: Pan (`Middle-drag`/`Space+drag`/mode Geser), Zoom ke kursor (`Scroll`), Fit (`F`), Geser halus pakai panah (`Arrow` / `Shift+Arrow`), Kunci (`L`), Always on Top (`Pin`), Warna latar kanvas, Titik grid.
- **Multi-Tab & Split-Screen**: `Ctrl+T`, `Ctrl+W`, `Ctrl+Tab`, `Alt+1..9`, `F2` rename, Split kiri–kanan & atas–bawah (termasuk *live mirror* tab yang sama dengan 2 kamera berbeda!).
- **Media (Gambar & Video)**: Drag & drop file/folder (`rayon` header-only read), Video putar di player OS + opsi `ffmpeg.exe` portable untuk thumbnail & *Pilih frame thumbnail*, Rotate 90° (`R`/`Shift+R`), Flip H/V (`Alt+H`/`Alt+V`), Duplikat (`Ctrl+D`), Hapus (`Del`), Ke depan/belakang, Simpan file asli, Buka lokasi file di Explorer.
- **Clipboard OS (`arboard`)**: Copy/Paste gambar langsung dari/ke aplikasi lain & antar tab (`Ctrl+C`/`Ctrl+X`/`Ctrl+V`).
- **Catatan & Grup**: Sticky notes (double-click edit, 8 warna, ukuran font), Grup (`Ctrl+G`, lepas grup, nama & warna).
- **Tata Ulang (Tidy)**: Live preview `Baris`, `Rata Baris`, `Kolom` + 6 mode urutan (`Posisi`, `Urutan masuk`, `Nama`, `Kecerahan`, `Warna`, `Acak`), slider jarak & lebar.
- **Cari Duplikat**: Paralel (`rayon`) — `Persis sama` (`SHA-1`) & `Mirip` (`64-bit dHash`), pilihan simpan (`Resolusi terbesar`/`Awal`/`Akhir`), cakupan papan/pilihan.
- **Palet Warna Dominan**: Ekstraksi histogram (`6/8/12/16` warna), `Tanpa BG`, klik salin HEX / salin semua.
- **Value & Filter**: `Normal`, `Abu-abu (G)`, `2-Tone`, `3-Tone`, `4-Tone` (aktif di kanvas maupun ekspor PNG).
- **Garis Bantu Perspektif (1–4 Titik)**: Clipped per gambar termasuk grid lengkung 4-titik fisheye, drag titik hilang, slider kerapatan garis & opasitas, kunci, reset, hapus (ikut dirender saat ekspor PNG).
- **Slideshow**: Mode `Kanvas` & `Fokus`, `Urut`/`Acak`, durasi kustom, progress bar, navigasi panah/`Esc`.
- **Cari Cepat (`Ctrl+K`)**: Cari nama file, teks catatan, atau nama grup.
- **Simpan/Buka/Ekspor**:
  - `.rdesk` (ZIP streaming tanpa base64)
  - Importer papan lama `.refdesk` / `.json` (diekstrak ke `refdesk_cache/` agar RAM tetap hemat)
  - **Ekspor PNG** (termasuk grup, catatan, perspektif, & value filter)
- **Kualitas Render & Skala UI**: `Rendah/Normal/Tinggi` & `75%/85%/100%/115%`.

## Catatan Video Thumbnail (Opsional)
Letakkan `ffmpeg.exe` di folder yang sama dengan `refdesk-native.exe` (atau di PATH sistem) agar thumbnail video & fitur *Pilih Frame Thumbnail* aktif otomatis. Tanpa `ffmpeg`, video tetap tampil dengan ikon play dan bisa diputar ganda di player bawaan OS.

## Build via GitHub Actions
Push isi repo ini ke branch `main` di GitHub → buka tab **Actions** → download artifact binary `refdesk-native-windows` (`.exe` portable).
