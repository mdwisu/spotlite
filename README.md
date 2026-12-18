# SpotLite

Pemutar musik bergaya Spotify yang **ultra-ringan, 100% portable, dan ditulis penuh dalam Rust** — terdiri dari **Server Musik ultra-ringan untuk Windows Server 2012+** dan **Aplikasi Desktop Native untuk Laptop** (tanpa browser, tanpa Electron, tanpa WebView2, dan tanpa perlu install Visual C++ Redistributable).

## Fitur Utama

- **2 Binary Portable Mandiri (`+crt-static`):**
  - **`spotlite-server.exe`** (~3,7 MB, **<15 MB RAM**, 0 OpenGL/GPU, 0 WebView2, 0 `VCRUNTIME140.dll`) — berjalan mulus di **Windows Server 2012 / 2012 R2** hingga Windows 11.
  - **`spotlite.exe`** (~6,3 MB, native `egui`/`eframe`, tanpa browser/Electron) — aplikasi desktop dark-mode modern bergaya Spotify untuk laptop.
- **Audio Jernih & Stabil:**
  - Dekoder **Windows Media Foundation (`IMFSourceReader`)** ke **32-bit Float PCM** untuk file `.m4a`/`.aac`/`.mp4` (bebas bug TNS/PNS), plus pure-Rust `symphonia` untuk **MP3, FLAC, OGG, WAV**.
  - **100% Lock-Free SPSC Ring Buffer (~3 detik)** untuk bebas *kresek* / *priority inversion* di WASAPI.
  - **HTTP `Range` (`206 Partial Content`) Auto-Resume** saat streaming jarak jauh dari VPS/server.
- **Cari Lagu & Simpan ke Server:**
  - Pencarian lagu cepat (`hl=id&gl=ID` — prioritas lagu tunggal dengan durasi akurat), tombol **`▶ Putar`** (lewat Server Stream Proxy anti-403), dan **`+ Simpan ke Server`** ke folder `downloads/`.
  - Instalasi **`yt-dlp.exe` 1-klik** langsung dari UI.
- **Manajemen Library Lengkap:** All Songs, Liked Songs, Play Queue, Custom Playlists (buat/rename/hapus), Live Search, Sort, Drag & Drop upload audio, dan **Hapus Lagu Permanen** dengan konfirmasi.
- **Keamanan & Kemudahan Server:**
  - Mode **jalan diam-diam di background** (`--background` tanpa jendela CMD, berhenti dengan `--stop`).
  - Proteksi password/token (`--token`), mode `--read-only`, dan batas upload 150 MB.
  - **Update Server 1-Klik / Drag & Drop Jarak Jauh** langsung dari `spotlite.exe` tanpa perlu buka RDP/CMD!

---

## Cara Pakai Cepat

### 1. Di Windows Server 2012 / Server Musik
Salin `spotlite-server.exe` ke folder musik (mis. `D:\music\`) lalu jalankan sekali:

```powershell
# Jalan diam-diam di background + lindungi dengan password
.\spotlite-server.exe --background --token GantiPasswordKamu
```

- Alamat koneksi & status tercatat otomatis di `spotlite-server.log`.
- Untuk berhenti kapan saja: `.\spotlite-server.exe --stop`
- Buka port `8787` di Windows Firewall (jalankan 1x sebagai Administrator):
  ```powershell
  netsh advfirewall firewall add rule name="SpotLite" dir=in action=allow protocol=TCP localport=8787
  ```
- Mode terminal player opsional di server: `.\spotlite-server.exe --tui --ascii`

### 2. Di Laptop (`spotlite.exe`)
1. Double-click `spotlite.exe`.
2. Klik **`Connect Server...`** di sidebar kiri atas → masukkan alamat server (mis. `http://<IP-SERVER>:8787`) dan password token → **`Connect`**.
3. Gunakan **`Cari Lagu +`** untuk mencari & menyimpan lagu ke server, atau **drag & drop** file audio langsung ke jendela SpotLite!
4. Untuk update `spotlite-server.exe` di masa depan, cukup **drag & drop `spotlite-server.exe` baru** ke jendela SpotLite (atau klik **`Update Server Sekarang`** di menu `Folders & Upload`).

---

## Build dari Source

Membutuhkan Rust toolchain (`stable-x86_64-pc-windows-msvc`):

```powershell
# Jalankan unit & integration tests (LAN server, Range 206, auth 401, Media Foundation, TUI)
cargo test

# Build server ultra-ringan untuk Windows Server 2012 (0 dependency GUI/OpenGL)
cargo build --release --no-default-features --features server --bin spotlite-server

# Build aplikasi desktop GUI untuk laptop (0 dependency server/TUI)
cargo build --release --no-default-features --features gui --bin spotlite
```

Hasil build:
- `target\release\spotlite-server.exe`
- `target\release\spotlite.exe`

## Lisensi

[MIT License](LICENSE)
