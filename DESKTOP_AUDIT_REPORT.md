# Hermes Desktop (`crates/hermes-desktop`) — Read-Only Deep Audit Report (Tahap 1)

**Tanggal Audit:** 2026-12-31  
**Cakupan:** Seluruh `crates/hermes-desktop/src/` (12 modul) serta titik integrasi nyata ke `hermes-cli::agent_factory`, `hermes-core::loop_runner`, `hermes-dashboard`, `hermes-memory`, `hermes-tools`, dan state lokal Windows (`%LOCALAPPDATA%\hermes\` & `D:\lembara-studio\`).  
**Mode:** 100% Read-Only (0 file kode diubah, 0 commit, 0 push).

---

## 1. Ringkasan Eksekutif

| Severitas | Jumlah | Ringkasan Dampak |
|---|---:|---|
| **CRITICAL** | **6** | Approval hang 120s tanpa modal/notifikasi, race condition streaming saat ganti sesi/profil, Windows `\\?\` UNC mematahkan `egui::Image` & `explorer.exe`, `SelectSession` menampilkan raw JSON `Role::Tool` sebagai bubble Hermes, `ext_budget_ledger` hardcode profil `"default"` (Cost Observatory profil `sosmed-studio` selalu `$0`), dan `build_production_agent_sync` mengabaikan `terminal.cwd` / `--workspace` (agent bekerja di folder `bin/` bukan `D:\lembara-studio`). |
| **HIGH** | **7** | Error merah hilang dalam 3,5 detik tanpa `desktop.log`/banner chat/riwayat copy, duplicate toast pada error startup agent, `by_model` menampilkan jumlah API calls sebagai `"Total Tokens"`, `ensure_agent()` memblokir `cmd_rx` saat koneksi MCP & me-reconnect MCP setiap ganti sesi, `CreateProfile` mewarisi `active_session_id` lama, `SendMessage` selesai tanpa refresh `Recent Sessions`, dan `Delete*`/`ExportBackup` menelan pesan error asli. |
| **MEDIUM** | **6** | Glyph emoji (`📁`, `📄`, `🔒`, `✓`, `✗`) berisiko tampil kotak `☐` di `Segoe UI`, `SwitchProfile` tidak membersihkan buffer UI profil lama, `Enter` di tengah teks menyisakan `\n`, `SelectSession`/startup tidak membersihkan `session_turn_leases` basi, tidak ada `on_exit` shutdown bersih, dan `ExportBackup` tidak menyertakan `kanban.json`. |
| **LOW** | **3** | Lampiran gambar >8 MB diam-diam turun jadi teks tanpa notifikasi, drag Kanban ke kolom yang sama tetap menulis ulang disk, dan `TurnEvent::SubagentUpdate` belum ditampilkan di UI Chat. |

---

## 2. Daftar Temuan Detail (Berbasis Bukti `path:line`)

### CRITICAL

#### [DESK-01] `CRITICAL` — Approval Queue Menyebabkan Agent Hang Diam-Diam Hingga 120 Detik di Chat
- **Lokasi:**
  - `crates/hermes-desktop/src/backend.rs:663-664` (`approval_queue: Some(Arc::clone(&self.dash.approvals))`, `approval_notifier: None`)
  - `crates/hermes-cli/src/agent_factory.rs:703-715` (`DashboardApprovalPrompter::new(..., Duration::from_secs(120))`)
  - `crates/hermes-desktop/src/app.rs:328` (`ActiveTab::CronApprovals => self.send_cmd(UiCommand::LoadCronAndApprovals)`)
- **Gejala di UI:** Saat agent memanggil perintah terminal yang butuh persetujuan (dangerous command), UI Chat hanya berhenti di status `"Streaming..."` tanpa popup/modal approval dan tanpa update badge `"Cron & Approvals (1)"`. Jika user tidak manual membuka tab Cron & Approvals, turn timeout setelah 120 detik lalu melempar **error merah**.
- **Akar Masalah:** `approval_notifier` diset `None`, sehingga tidak ada event yang dikirim ke `egui` saat `PendingApproval` masuk ke `dash.approvals`.
- **Rencana Perbaikan:** Suntikkan `approval_notifier` di `backend.rs:664` yang langsung menembakkan `BackendEvent::CronAndApprovalsLoaded` + `BackendEvent::Toast` (non-error/peringatan) + membuka **Approval Modal** langsung di atas UI Chat (dengan tombol Allow Once / Allow Session / Deny).

#### [DESK-02] `CRITICAL` — Race Condition Streaming Saat `SwitchProfile` / `NewSession` / `SelectSession` / `DeleteSession`
- **Lokasi:**
  - `crates/hermes-desktop/src/backend.rs:423-426` (`invalidate_agent`)
  - `crates/hermes-desktop/src/backend.rs:744-844` (`SwitchProfile`, `NewSession`, `SelectSession`, `DeleteSession`)
  - `crates/hermes-desktop/src/app.rs:495-545` (`apply_turn_event`)
- **Gejala di UI:** Jika user klik `+ New Chat`, pilih sesi lain, atau pindah profil saat agent masih streaming, teks balasan sesi lama terus mengalir masuk dan menimpa chat sesi baru!
- **Akar Masalah:** `invalidate_agent()` hanya melakukan `self.cached_agent = None; self.active_interrupts = None;` tanpa memanggil `intr.interrupt(...)`, dan `TurnEvent` yang dikirim ke `ev_tx` tidak membawa `session_id` sehingga `app.rs` memasukkannya ke sesi apa pun yang sedang aktif.
- **Rencana Perbaikan:**
  1. Panggil `intr.interrupt(Some("desktop:session_switch"), false).await` sebelum membatalkan `cached_agent`.
  2. Tag `BackendEvent::TurnEvent { session_id, event }` dan `BackendEvent::TurnCompleted { session_id }`, lalu di `app.rs` abaikan event jika `session_id != self.active_session_id`.

#### [DESK-03] `CRITICAL` — Prefix UNC Windows `\\?\` dari `canonicalize()` Mematahkan Preview Gambar `egui::Image` & `explorer.exe`
- **Lokasi:**
  - `crates/hermes-desktop/src/files_core.rs:106,118` (`std::fs::canonicalize`)
  - `crates/hermes-desktop/src/views/files.rs:321-340` (`path_to_file_uri`, `open_externally`)
- **Gejala di UI:** Di Windows, saat membuka file `.png`/`.jpg`/`.webp` di tab **Workspace Files**, gambar gagal dimuat (kosong/error loader), dan tombol **"Open Externally"** gagal membuka file biner/gambar di Windows Explorer.
- **Akar Masalah:** `std::fs::canonicalize` di Windows mengembalikan extended-length UNC path `\\?\D:\lembara-studio\04-bahan-mentah\img.png`. Fungsi `path_to_file_uri` mengubah `\` → `/` menjadi `//?/D:/...`, lalu mendeteksi `starts_with('/')` dan menghasilkan URI cacat **`file:////?/D:/lembara-studio/...`**. Demikian juga `explorer.exe` gagal saat menerima argumen berawalan `\\?\`.
- **Rencana Perbaikan:** Tambahkan helper `strip_windows_verbatim_prefix(path: &Path) -> PathBuf` (menghapus `\\?\` dan `\\?\UNC\` pada Windows) sebelum membentuk URI `file:///D:/...` dan sebelum memanggil `explorer.exe`. Gunakan `url::Url::from_file_path` untuk URI yang valid 100% termasuk spasi/Unicode.

#### [DESK-04] `CRITICAL` — `SelectSession` Menampilkan Raw JSON `Role::Tool` & Bubble Kosong Sebagai Pesan `"Hermes"`
- **Lokasi:**
  - `crates/hermes-desktop/src/backend.rs:809-823` (`SelectSession`)
  - `crates/hermes-desktop/src/views/chat.rs:116-140` (`if msg.role == "user" { ... } else { ... }`)
- **Gejala di UI:** Saat mengklik riwayat sesi lama di **Recent Sessions**, seluruh pesan hasil tool (`role == "tool"`) berisi JSON mentah ribuan karakter muncul sebagai kartu balasan `"Hermes"`, dan pesan assistant yang hanya berisi `tool_calls` (tanpa teks) muncul sebagai kartu `"Hermes"` kosong.
- **Akar Masalah:** `SelectSession` hanya memfilter `Role::System`, tidak memfilter `Role::Tool` dan tidak melampirkan `tool_calls` sebagai pills atau menyembunyikan pesan tool-only kosong.
- **Rencana Perbaikan:** Di `SelectSession`, skip `Role::Tool` dari list bubble chat utama (atau agregasikan statusnya sebagai `ToolPillUi` pada pesan assistant sebelumnya), dan skip pesan assistant yang `content.trim().is_empty() && reasoning.trim().is_empty() && tools.is_empty()`.

#### [DESK-05] `CRITICAL` — `ext_budget_ledger` Hardcode Profil `"default"` Sehingga Cost Observatory Profil `sosmed-studio` Selalu `$0.0000`
- **Lokasi:**
  - `crates/hermes-core/src/loop_runner.rs:266` (`guard.record_usage(&agent.session_id, "default", &agent.config.model, u)`)
  - `crates/hermes-dashboard/src/lib.rs:219-227` (`budget_observatory(profile)` → `g.snapshot(None, profile)` & `daily_series_last_n_days(&db, profile, 14)`)
- **Gejala di UI:** Saat memakai profil `sosmed-studio`, tab **Cost & Router** menampilkan `Daily Spend: $0.0000`, `Monthly Spend: $0.0000`, dan grafik 14 hari kosong (`"No spend recorded in the last 14 days"`) walaupun sudah banyak melakukan chat!
- **Akar Masalah:** Setiap profil sudah punya `state.db` terisolasi sendiri (`profiles/sosmed-studio/state.db`), tetapi `loop_runner.rs:266` selalu menulis kolom `profile = "default"`, sementara `budget_observatory("sosmed-studio")` memfilter `WHERE profile = 'sosmed-studio'`.
- **Rencana Perbaikan:** Tambahkan field `profile: String` pada `AgentConfig` (diisi dari nama profil aktif) atau pada `budget_observatory` jangan memfilter `WHERE profile = ?` secara ketat bila `state.db` sudah terisolasi per-profil (agregasi seluruh baris pada DB profil tersebut).

#### [DESK-06] `CRITICAL` — `build_production_agent_sync` Mengabaikan `terminal.cwd` / `HERMES_WORKSPACE_DIR` / `--workspace`
- **Lokasi:**
  - `crates/hermes-cli/src/agent_factory.rs:598` (`let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));`)
  - `crates/hermes-desktop/src/backend.rs:391-411,647-670` (`effective_workspace_dir()` tidak diteruskan ke `ProductionAgentOptions`)
- **Gejala di UI:** Saat `hermes-desktop.exe` dibuka lewat double-click dari `%LOCALAPPDATA%\hermes\bin\` (atau shortcut desktop), tab **Workspace Files** menampilkan `D:\lembara-studio`, tetapi tool `read_file`, `write_file`, `search_files`, dan `terminal` milik agent berjalan di `C:\Users\sulham\AppData\Local\hermes\bin\`! Hal ini memicu error *"file not found"* saat agent mencoba mengakses file di `D:\lembara-studio`.
- **Akar Masalah:** `build_production_agent_sync` selalu memakai `std::env::current_dir()` sebagai `cwd` untuk `agent_cfg.cwd`, `LocalBackend`, dan `Project` skills root, tidak membaca `opts.cfg.terminal.cwd` maupun `HERMES_WORKSPACE_DIR`.
- **Rencana Perbaikan:** Resolusi `cwd` di `build_production_agent_sync` secara berurutan: `HERMES_WORKSPACE_DIR` (dari `opts.dotenv`) → `opts.cfg.terminal.cwd` → `std::env::current_dir()`, dan pastikan `backend.rs` meneruskan `workspace_override` bila diberikan lewat `--workspace`.

---

### HIGH

#### [DESK-07] `HIGH` — Sumber "Error Merah" Cepat Hilang (3,5s), Duplikat, Tanpa `desktop.log`, & Tanpa Riwayat Copyable
- **Lokasi:**
  - `crates/hermes-desktop/src/toast.rs:36` (`let ttl = Duration::from_millis(3500);`)
  - `crates/hermes-desktop/src/main.rs:28-35` (tidak memanggil `set_log_file_redirect`, `eprintln!` hilang di `windows_subsystem = "windows"`)
  - `crates/hermes-desktop/src/backend.rs:848-852` (memancarkan `TurnEvent::TurnError` **sekaligus** `self.toast(e, true)` → 2 toast merah kembar!)
  - `crates/hermes-desktop/src/app.rs:545-548` (`TurnEvent::TurnError` hanya mendorong toast sementara, tidak meninggalkan pesan error di Chat)
  - Semua panggilan error toast di `backend.rs`: baris `484` (Files list), `780` (CreateProfile — raw JSON), `851` (SendMessage ensure_agent), `919` (KanbanCreate), `941` (KanbanUpdate), `949` (KanbanComment), `957` (KanbanDelete), `964` (ReadFile), `980` (WriteFile), `1004` (SaveMemory — raw JSON), `1032` (SaveSkill — raw JSON), `1065` (SaveRouter — raw JSON), `1095` (CreateCron — raw JSON), `1122` (ResolveApproval), `1159` (SaveMcp — raw JSON), `1237` (SaveSettings — raw JSON), `1266` (SaveEnvKey — raw JSON), `1278-1280` (ExportBackup).
- **Gejala di UI:** Saat terjadi error (mis. provider 4xx/5xx, config invalid, atau validasi API), muncul 1–2 kotak merah di pojok kanan bawah berisi raw JSON `{"error":"..."}` yang langsung lenyap dalam 3,5 detik sehingga user tidak sempat membaca atau menyalin errornya.
- **Rencana Perbaikan:**
  1. Di `main.rs`, aktifkan `hermes_types::redaction::set_log_file_redirect(Some(root_paths.home().join("logs").join("desktop.log")))` saat startup.
  2. Parse field `"error"` dari JSON response sebelum ditampilkan ke toast (bukan raw `{"error":"..."}`), hapus toast duplikat di `backend.rs:851`, naikkan TTL error toast menjadi 7 detik + tombol `Copy` & `×`.
  3. Saat `TurnEvent::TurnError(err)` tiba, tampilkan **banner/kartu error persisten** di dalam Chat (dengan tombol `Copy Error`) dan simpan semua error ke `app.error_history` (bisa dilihat & di-copy di tab **Live Telemetry**).

#### [DESK-08] `HIGH` — `Total Tokens` & Grafik Per-Model di Tab Cost & Router Salah Menampilkan Jumlah Calls Sebagai Tokens
- **Lokasi:**
  - `crates/hermes-desktop/src/backend.rs:545-552` (`stats["calls"].as_i64().unwrap_or(0)`)
  - `crates/hermes-desktop/src/views/ops.rs:34,59-64,218-221` (`let total_tokens: i64 = ...; format!("${cost:.4}  ·  {} tok", ...)`)
- **Gejala di UI:** Kartu **"Total Tokens"** dan label `tok` pada daftar model sebenarnya menampilkan jumlah *API calls* (mis. `3 tok` padahal 15.000 token), padahal `hermes-dashboard` sudah mengirim `stats["input_tokens"]` dan `stats["output_tokens"]` (`hermes-dashboard/src/lib.rs:251-256`).
- **Rencana Perbaikan:** Jumlahkan `stats["input_tokens"].as_i64() + stats["output_tokens"].as_i64()` di `backend.rs:549` (atau simpan `(model, cost, calls, total_tokens)`).

#### [DESK-09] `HIGH` — `ensure_agent()` Berjalan Inline di `cmd_rx` & Reconnect MCP Berulang Setiap Ganti Sesi
- **Lokasi:**
  - `crates/hermes-desktop/src/backend.rs:644-674,847`
  - `crates/hermes-cli/src/agent_factory.rs:957-986` (`build_production_agent`)
- **Gejala di UI:** Jika user punya MCP server yang lambat/timeout (10s), seluruh command UI (`SwitchProfile`, `ListFiles`, `Kanban`, `Settings`) ikut membeku saat `SendMessage` memanggil `ensure_agent().await`. Selain itu `built.mcp_manager` langsung di-drop di akhir `ensure_agent()` dan MCP dikoneksikan ulang setiap kali user klik `+ New Chat` atau pilih sesi lain.
- **Rencana Perbaikan:** Simpan satu `shared_mcp: Arc<McpManager>` per-profil di `WorkerState` (hanya reconnect saat `SwitchProfile` / `SaveMcp` / `DeleteMcp`), dan jalankan inisialisasi agent berat di luar blocking `cmd_rx` bila perlu.

#### [DESK-10] `HIGH` — `CreateProfile` Tidak Mereset `active_session_id`
- **Lokasi:** `crates/hermes-desktop/src/backend.rs:774-778`
- **Gejala di UI:** Setelah membuat profil baru via modal `+` di sidebar, chat pertama di profil baru memakai `active_session_id` milik profil sebelumnya.
- **Rencana Perbaikan:** Generate `desk_<uuid>` baru saat `CreateProfile` sukses (sama seperti `SwitchProfile`) dan emit `BackendEvent::SessionSelected` kosong.

#### [DESK-11] `HIGH` — `Recent Sessions` Tidak Diperbarui Setelah Turn Chat Selesai
- **Lokasi:** `crates/hermes-desktop/src/backend.rs:883-887`
- **Gejala di UI:** Setelah user memulai chat baru dan selesai menerima balasan, sesi tersebut tidak muncul di daftar **RECENT SESSIONS** sidebar sampai aplikasi ditutup-buka ulang atau klik `+ New Chat`.
- **Rencana Perbaikan:** Panggil `UiCommand::RefreshSessions` (atau langsung reload daftar sesi di worker) setelah `TurnCompleted`.

#### [DESK-12] `HIGH` — `DeleteSession`, `DeleteCron`, `DeleteMcp` Menelan HTTP Error Secara Diam-Diam
- **Lokasi:**
  - `crates/hermes-desktop/src/backend.rs:831-838` (`DeleteSession`)
  - `crates/hermes-desktop/src/backend.rs:1100-1109` (`DeleteCron` — selalu toast `"Cron job deleted."` meski gagal)
  - `crates/hermes-desktop/src/backend.rs:1164-1174` (`DeleteMcp` — selalu toast `"Deleted MCP server"` meski gagal)
  - `crates/hermes-desktop/src/backend.rs:1278` (`ExportBackup` — membuang body error asli)
- **Rencana Perbaikan:** Cek `r.status < 300` pada seluruh operasi `DELETE`/`GET` dan tampilkan pesan error ter-parse bila gagal.

#### [DESK-13] `HIGH` — `TurnEvent::TurnError` di `backend.rs:849-851` Menembakkan 2 Toast Merah Sekaligus
- **Lokasi:** `crates/hermes-desktop/src/backend.rs:848-852`
- **Akar Masalah:** Saat `ensure_agent()` gagal (mis. API key kosong / `config.yaml` rusak), `backend.rs` mengirim `TurnEvent::TurnError(e)` (yang memicu `toasts.push` di `app.rs:547`) **dan** memanggil `self.toast(e, true)` (memicu `toasts.push` kedua di `app.rs:335`).
- **Rencana Perbaikan:** Hapus panggilan `self.toast(e, true)` ganda di `backend.rs:851` (biarkan `TurnEvent::TurnError` yang menanganinya secara terpusat di `app.rs`).

---

### MEDIUM

#### [DESK-14] `MEDIUM` — Sisa Glyph Emoji (`📁`, `📄`, `🔒`, `✓`, `✗`) Berpotensi Tampil Kotak `☐` di `Segoe UI`
- **Lokasi:**
  - `crates/hermes-desktop/src/views/files.rs:101` (`"📁"`, `"📄"`)
  - `crates/hermes-desktop/src/views/ops.rs:647` (`"🔒 token set"`), `689` (`"✓ Connected"`), `707` (`"✗ Test failed"`)
- **Akar Masalah:** `install_system_fonts()` memuat `segoeui.ttf` (bukan `seguiemj.ttf`), sehingga emoji berwarna seperti `📁`, `📄`, `🔒` tidak memiliki glyph di font proportional dan tampil sebagai `☐` di Windows.
- **Rencana Perbaikan:** Ganti dengan tag teks bersih/styled badge (`[DIR]` / `[FILE]` atau ikon vektor `egui::Painter`, `Token set`, `Connected`, `Failed`) agar 100% bebas kotak `☐` di semua mesin Windows.

#### [DESK-15] `MEDIUM` — `SwitchProfile` Tidak Membersihkan State UI Profil Lama
- **Lokasi:** `crates/hermes-desktop/src/app.rs:339-360`, `crates/hermes-desktop/src/backend.rs:744-750`
- **Gejala di UI:** Saat pindah dari `default` ke `sosmed-studio`, file yang sebelumnya terbuka di tab **Workspace Files** (`app.opened_file`), skill yang dipilih (`app.selected_skill`), dan hasil `app.mcp_test_results` masih menampilkan data profil lama.
- **Rencana Perbaikan:** Reset `opened_file`, `file_editor_buf`, `selected_skill`, `skill_editor_name`, `skill_editor_buf`, `mcp_test_results`, dan `messages` saat `active_profile` berubah.

#### [DESK-16] `MEDIUM` — Menekan `Enter` dengan Kursor di Tengah Teks Composer Menyisakan Newline
- **Lokasi:** `crates/hermes-desktop/src/views/chat.rs:265-278`
- **Akar Masalah:** `TextEdit::multiline` menyisipkan `\n` pada posisi kursor, tetapi `if app.chat_input.ends_with('\n') { app.chat_input.pop(); }` hanya menghapus `\n` di akhir string.
- **Rencana Perbaikan:** Cek `ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter))` **sebelum** merender `TextEdit` bila composer sedang fokus (atau gunakan `consume_key` saat `has_focus` pada frame sebelumnya), sehingga `Enter` tidak pernah menyisipkan newline liar.

#### [DESK-17] `MEDIUM` — Tidak Ada `cleanup_stale_turn_leases()` Saat Startup & Tidak Ada Graceful Shutdown `on_exit()`
- **Lokasi:** `crates/hermes-desktop/src/backend.rs:326-365`, `crates/hermes-desktop/src/app.rs:610-635`
- **Gejala di UI:** Jika `hermes-desktop.exe` di-kill paksa saat turn berjalan, `session_turn_leases` bisa menyisakan lease lama (meski `acquire_turn_lease` sudah mengecek PID mati, pembersihan eksplisit saat startup + `on_exit` membatalkan turn aktif & melepaskan lease jauh lebih aman).
- **Rencana Perbaikan:** Panggil `db.cleanup_stale_turn_leases()` saat inisialisasi `WorkerState`, dan implementasikan `eframe::App::on_exit` untuk mengirim `UiCommand::StopTurn` sebelum jendela ditutup.

#### [DESK-18] `MEDIUM` — `ExportBackup` (`.tar.gz`) Belum Menyertakan `kanban.json`
- **Lokasi:** `crates/hermes-dashboard/src/pro.rs:703-721`
- **Akar Masalah:** `handle_backup_get` menyertakan `config.yaml`, `SOUL.md`, `memories/`, `skills/`, `cron/jobs.json`, dan `state.db`, tetapi lupa memasukkan `kanban.json`.
- **Rencana Perbaikan:** Tambahkan `append_file_to_tar(&mut tar, "kanban.json", &prof_dir.join("kanban.json"))`.

#### [DESK-19] `MEDIUM` — Layout Horizontal di `views/ops.rs` (Settings & MCP Form) Berpotensi Sempit pada Lebar Minimum `960×640`
- **Lokasi:** `crates/hermes-desktop/src/views/ops.rs:565-610,874-965`
- **Akar Masalah:** Baris input horizontal (`Key:` + `Value:` + `Save Key`, dan `Default Model:` + `Provider:`) menggunakan `ui.horizontal` dengan `desired_width` tetap sehingga pada lebar jendela minimum `960px` (area tengah ~`672px` setelah sidebar `256px`), tombol paling kanan dapat terpotong.
- **Rencana Perbaikan:** Ganti baris input multi-field panjang di `ops.rs` menjadi `ui.horizontal_wrapped(...)` atau grid 2 kolom agar tetap rapi di `960×640`.

---

### LOW

#### [DESK-20] `LOW` — Lampiran Gambar >8 MB Diam-Diam Diturunkan Menjadi Referensi File Biasa
- **Lokasi:** `crates/hermes-desktop/src/backend.rs:1329-1331`
- **Rencana Perbaikan:** Beri toast info/warning bila gambar melebihi 8 MB (atau naikkan batas aman) agar user tahu gambar tidak dikirim sebagai `ImageUrl` base64.

#### [DESK-21] `LOW` — Drag-and-Drop Kanban ke Kolom yang Sama Tetap Memicu Penulisan Disk
- **Lokasi:** `crates/hermes-desktop/src/views/kanban.rs:197-199`
- **Rencana Perbaikan:** Cek apakah status baru berbeda dari status lama task sebelum mengirim `UiCommand::KanbanUpdate`.

#### [DESK-22] `LOW` — `TurnEvent::SubagentUpdate` Belum Ditampilkan di UI Chat
- **Lokasi:** `crates/hermes-desktop/src/app.rs:549`
- **Rencana Perbaikan:** Tampilkan badge/pill status subagent pada kartu assistant aktif saat `delegate_task` berjalan.

---

## 3. Hasil Pengecekan State Lokal Windows (Tanpa Membocorkan Secret)

1. **`C:\Users\sulham\AppData\Local\hermes\`** (direktori terverifikasi ada):
   - Berisi `bin/`, `chrome-profile/`, `cron/`, `logs/`, `memories/`, `profiles/`, `.env`, `.vault_key`, `config.yaml`, `desktop_prefs.json`, `SOUL.md`, `state.db` (`19,7 MB` + `-wal`/`-shm`).
   - **`logs/`**: Hanya terdapat `tui.log` (`218 bytes`, 27 Des 2026). **Tidak ada `desktop.log`** — mengonfirmasi Temuan **[DESK-07]** bahwa seluruh log error `hermes-desktop.exe` selama ini hilang karena `windows_subsystem = "windows"` tidak mengalihkan `log_stderr` ke file.
   - **Tidak ada `kanban.json`** di root maupun di `profiles\sosmed-studio\` (normal, `kanban_core::load_kanban` menangani ketiadaan file dengan rapi tanpa error).
2. **`C:\Users\sulham\AppData\Local\hermes\profiles\sosmed-studio\`**:
   - Berisi `memories/`, `skills/`, `.env`, `.vault_key`, `config.yaml` (`499 bytes`), `SOUL.md` (`2.403 bytes`), `state.db` (`2,3 MB` + `state.db-wal` `3,2 MB`).
   - Catatan akses: Pembacaan isi file mentah di bawah `AppData\Local\hermes\` dibatasi oleh sandbox workspace (hanya listing direktori yang diizinkan); tidak ada secret/API key yang dibaca maupun dicetak.
3. **`D:\lembara-studio\`**:
   - Berisi `README.md`, `tools/`, `.venv/`, serta folder kerja `00-brand`, `01-riset`, `02-strategi`, `03-skrip`, `04-bahan-mentah`, `05-siap-upload`, `06-analitik`.
   - Mengonfirmasi relevansi langsung Temuan **[DESK-03]** (preview gambar & `Open Externally` di folder `04-bahan-mentah` / `05-siap-upload` terdampak prefix `\\?\` Windows) dan **[DESK-06]** (agent tools harus memakai `D:\lembara-studio` sebagai `cwd`, bukan folder `bin/` tempat `.exe` berada).

---

## 4. Rencana Perbaikan Tahap 2 (Lokal Windows Saja — Tanpa Push GitHub)

Diurutkan berdasarkan dampak tertinggi:

1. **Prioritas 1 — Perbaikan Runtime & Concurrency Kritis (`DESK-01`, `DESK-02`, `DESK-06`, `DESK-09`, `DESK-17`):**
   - Sambungkan `approval_notifier` + **Approval Modal** langsung di `app.rs` agar permintaan approval tool tidak pernah hang diam-diam.
   - Interrupt turn aktif pada `SwitchProfile`/`NewSession`/`SelectSession`/`DeleteSession` + tag `session_id` pada `TurnEvent`/`TurnCompleted`.
   - Perbaiki resolusi `cwd` di `agent_factory.rs` (`HERMES_WORKSPACE_DIR` → `cfg.terminal.cwd` → `current_dir`) + teruskan `--workspace` dari `hermes-desktop`.
   - Share `Arc<McpManager>` per-profil agar tidak reconnect MCP setiap ganti sesi + tambahkan `cleanup_stale_turn_leases()` & `on_exit()`.
2. **Prioritas 2 — Observabilitas Error & Eliminasi Error Merah Misterius (`DESK-07`, `DESK-12`, `DESK-13`):**
   - Alihkan `log_stderr` ke `%LOCALAPPDATA%\hermes\logs\desktop.log` saat startup `hermes-desktop`.
   - Tampilkan **Error Banner persisten + tombol Copy** di Chat saat `TurnError`, parse field `"error"` dari JSON API, hapus duplicate toast, naikkan TTL error toast ke 7 detik + simpan riwayat error di tab Telemetry, dan tangani error HTTP pada `Delete*`/`ExportBackup`.
3. **Prioritas 3 — Kompatibilitas Windows Files, Chat History & Budget Accuracy (`DESK-03`, `DESK-04`, `DESK-05`, `DESK-08`, `DESK-10`, `DESK-11`):**
   - Strip prefix UNC `\\?\` pada Windows untuk `path_to_file_uri` (via `Url::from_file_path`) dan `open_externally`.
   - Filter `Role::Tool` & bubble kosong saat `SelectSession`, dan refresh `Recent Sessions` setelah `TurnCompleted`.
   - Perbaiki profil `ext_budget_ledger` / `budget_observatory` + perbaiki tampilan `Total Tokens` (pakai `input_tokens + output_tokens`, bukan `calls`).
   - Reset `active_session_id` saat `CreateProfile` & bersihkan buffer UI saat `SwitchProfile` (`DESK-15`).
4. **Prioritas 4 — Polish UX, Glyph, Composer & Backup (`DESK-14`, `DESK-16`, `DESK-18`, `DESK-19`, `DESK-20`, `DESK-21`, `DESK-22`):**
   - Ganti emoji `📁`/`📄`/`🔒`/`✓`/`✗` dengan badge/ikon bebas `☐`.
   - Perbaiki konsumsi `Enter` di `chat.rs` agar tidak menyisakan `\n` di tengah teks.
   - Sertakan `kanban.json` di `ExportBackup`, rapikan `horizontal_wrapped` di `ops.rs` untuk `960×640`, hindari redundant Kanban write pada drop ke kolom yang sama, dan tampilkan `SubagentUpdate`.
5. **Verifikasi Lokal:**
   - Tambahkan regression tests di `crates/hermes-desktop/tests/desktop_headless_tests.rs` (Windows `\\?\` URI stripping, filter `Role::Tool` pada `SelectSession`, budget tokens vs calls, dan error JSON parsing).
   - Jalankan `cargo fmt --all -- --check`, `cargo test --workspace --offline -j 2`, `cargo clippy --workspace --all-targets --offline -j 2 -- -D warnings`, serta `cargo build -p hermes-desktop --release --offline -j 2` (lokal saja, tanpa commit/push).
