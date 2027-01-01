# 🦀 Ferrobot

Userbot Telegram dengan Rust murni, langsung di atas MTProto lewat
[grammers](https://crates.io/crates/grammers-client). Tanpa TDLib, SQLite atau OpenSSL; satu-satunya kode
C/assembly ada di `ring`, untuk HTTPS.

## Mulai

Program siap pakai ada di [Releases](https://github.com/inipew/ferrobot/releases): `x86_64` dan `aarch64`
`linux-musl` untuk VPS, `aarch64-linux-android` untuk HP. Atau build sendiri seperti di bawah.

```sh
cargo build --release          # lewati kalau memakai program siap pakai
./target/release/ferrobot      # tanya api_id, api_hash dan login, lalu langsung jalan
```

`api_id` dan `api_hash` diambil di <https://my.telegram.org/apps>. Jawabannya disimpan di `config.toml`; pengaturan
lain ada di `config.example.toml`. Bot berjalan selama terminalnya terbuka.

### Pasang ke sistem (VPS)

```sh
chmod +x ferrobot-x86_64-unknown-linux-musl
sudo ./ferrobot-x86_64-unknown-linux-musl install
```

Untuk Linux dengan systemd. Program disalin ke `/opt/ferrobot`, program pendukung dipasang, lalu bot berjalan
sebagai service `ferrobot` yang menyala sendiri saat boot. `config.toml` dan `data` di folder tempat perintah
dijalankan ikut disalin, jadi tidak perlu login lagi; kalau belum ada, semuanya ditanyakan. Hentikan dulu bot
yang masih berjalan. Menjalankannya lagi mengganti versi tanpa menyentuh config dan data.

`uninstall` menghapus service-nya; login dan data tetap ada. Bot berjalan sebagai user biasa `ferrobot`, jadi
`.sh` tidak punya hak root.

Kirim `.ping` di chat mana pun. `.help` membuka menu command per kelompok,
`.help grup` isi satu kelompok, `.help ban` detail satu command.

`TG_API_ID`, `TG_API_HASH` dan `FERROBOT_PROXY` menimpa isi config. Log lebih detail:
`RUST_LOG=debug`.

## Docker

ffmpeg, tesseract, Poppler dan espeak-ng sudah ada di image. yt-dlp dan Deno diunduh bot ke `data/bin`.

```sh
cp config.example.toml config.toml        # isi api_id dan api_hash
mkdir -p data && sudo chown -R 1000:1000 data config.toml
docker compose build
docker compose run --rm ferrobot login    # nomor, kode, password 2FA
docker compose up -d
docker compose logs -f
```

- **Sudah punya bot yang berjalan tanpa Docker?** Hentikan dulu, lalu pakai folder `data` dan `config.toml`
  yang sama; tidak perlu login lagi. Jangan jalankan keduanya bersamaan.
- **Versi baru:** `git pull`, lalu `docker compose up -d --build`. `.update pasang` tidak bisa dipakai di
  dalam container.
- **Menghentikan:** `docker compose stop`. Setelah `.shutdown`, Docker menyalakannya lagi.
- **Proxy di mesin yang sama** (`127.0.0.1`): aktifkan `network_mode: host` di `compose.yaml`.
- User lain dari 1000, atau zona waktu lain: isi `PUID`, `PGID` dan `TZ` di file `.env`.

## Bot asisten (untuk tombol)

Telegram tidak mengizinkan akun user mengirim tombol, hanya bot. Supaya menu dan notes punya tombol:

1. Buat bot di @BotFather, lalu `/setinline` untuk bot itu (teks placeholder bebas).
2. Isi `bot_token` di `config.toml` (atau `FERROBOT_BOT_TOKEN`), lalu `.restart`.

Tanpa bot, semua tetap jalan sebagai teks. Tombol hanya bereaksi ke akunmu.

### Bot asisten untuk orang lain

Tekan Start di bot itu sekali dari akunmu. Selama tidak ada yang diaktifkan di bawah ini, bot diam
saja ke orang lain.

- `.botpm on`: pesan orang ke bot diteruskan ke chat-mu dengan bot. **Reply** di sana untuk menjawab,
  teks maupun file; orangnya hanya melihat bot, bukan akunmu. Balas dengan `/ban`, `/unban`, atau
  `/info`, atau pakai tombol Blokir.
- `.botcmd harga Mulai 10rb, {name}`: orang yang mengirim `/harga` mendapat jawaban itu. Reply ke pesan
  untuk memakai file. `.botcmd start ...` mengganti sapaan. Penanda, tombol `[[Teks | link]]`, dan
  `%%%` sama seperti notes.
- `.share` (reply ke file atau pesan): membuat link `t.me/bot?start=kode`. Ulangi dengan
  `.share kode` untuk menambah isi, sampai 10. **Siapa pun yang punya linknya bisa mengambil**, dan
  kode buatan sendiri lebih mudah ditebak. `.unshare kode` mematikannya.

Salinan file disimpan di chat-mu dengan bot; menghapus chat itu mematikan file di command dan link.
Setiap orang dibatasi 20 pesan per menit. Mengganti `bot_token` ke bot lain berarti mulai dari kosong.

## Command

| Plugin | Command |
| --- | --- |
| core | `help` `ping` `alive` `sudo` `alias` `unalias` `tasks` `cancel` `logs` `logchat` `restart` `shutdown` |
| admin | `ban` `dban` `unban` `kick` `mute` `unmute` `lock` `unlock` `zombies` `promote` `demote` `admins` `pin` `unpin` `del` `purge` `purgeme` |
| guard | `guard` `antiflood` `blacklist` `unblacklist` `cleanservice` `fsub` |
| antispam | `antispam` |
| captcha | `captcha` |
| greetings | `setwelcome` `setgoodbye` `clearwelcome` `cleargoodbye` `greetings` |
| nightmode | `nightmode` |
| globals | `gban` `ungban` `gmute` `ungmute` `gkick` `glist` |
| taglog | `taglog` |
| reminders | `remind` `reminders` `unremind` |
| schedule | `schedule` `schedules` `unschedule` |
| profile | `autoname` `autobio` |
| snips | `snip` `snips` `unsnip` |
| whisper | `wspr` |
| warns | `warn` `unwarn` `warns` `resetwarn` `warnset` |
| notes | `save` `get` `notes` `clear`, atau cukup kirim `#nama` |
| filters | `filter` `filters` `stop` `stopall` |
| afk | `afk` `afkset` |
| pmpermit | `pmpermit` `setpm` `approve` `disapprove` `approved` `block` `unblock` |
| pictures | `q` `meme` `qr` |
| clips | `trim` `compress` `audio` `voice` `gif` `bulat` `frame` `mediainfo` |
| stickers | `kang` `kangpack` `unkang` `setemoji` `pack` `getsticker` |
| files | `dl` `ul` `ls` |
| archive | `zip` `unzip` |
| ocr | `ocr` |
| pdf | `pdf` |
| tts | `tts` |
| internet | `cuaca` `wiki` `kurs` `paste` `web` |
| ytdlp | `yt` `song` `yts` `ytcookies` |
| feeds | `rss` `feeds` `unrss` |
| ai | `ai` `rich` |
| botpm | `botpm` `botcmd` `botcmds` `delbotcmd` `share` `shares` `unshare` |
| misc | `id` `whois` `chatinfo` `tr` `react` `fsave` |
| scripts | `eval` `paket` `install` `uninstall` `reload` |
| shell | `sh` (mati secara default) |
| status | `status` |
| sysinfo | `sysinfo` |
| speedtest | `speedtest` |
| update | `update` |
| deps | `deps` |
| backup | `backup` `restore` |
| autodel | `autodel` |

Target bisa lewat reply, `@username`, atau ID. Durasi: `30m`, `2h`, `7d`.

- **`.purge` lebih dari 100 pesan** menampilkan jumlahnya dan meminta konfirmasi dulu. Tombolnya berlaku
  5 menit dan hangus kalau bot dimulai ulang. Tanpa bot asisten: ulangi dengan `.purge yakin`.
- **Chat tetap rapi:** `.autodel on` menghapus hasil command kecil (`.ping`, `.help`, `.status` dan
  sejenisnya) dan semua pesan error setelah 30 detik. `.autodel 1m` mengubah waktunya, `.autodel whois`
  menambah atau mengeluarkan satu command. Pesan yang sudah kamu edit dan panel yang tombolnya sudah
  dipakai tidak dihapus.
- **Salah ketik?** Edit pesannya. Command dijalankan dari hasil edit (sampai 10 menit).
- **Alias:** `.alias b ban 1d`, lalu `.b spam`
- **Batalkan:** reply `.cancel` ke command yang masih jalan, atau lihat `.tasks`

## Notes dan filter

- Isian: `{name}` `{mention}` `{username}` `{id}` `{chat}` `{tanggal}` `{jam}`
- Pesan rich: kalau isinya memuat `# Judul` atau tabel Markdown, atau disimpan dari pesan rich, note,
  filter dan sambutan dikirim dengan judul dan tabel asli. Isian, tombol dan variasi tetap berlaku.
  Gambar di dalam pesan rich tidak ikut tersimpan.
- Tombol: `[[Situs | https://contoh.com]]`. Yang sebaris menjadi satu baris tombol.
- Beberapa variasi acak: pisahkan dengan `%%%`
- `.filter hai, halo | Hai {name}` · `.filter =p | ...` hanya kalau pesannya persis `p`
- `.filter judi, slot | {hapus}` menghapus pesannya

## Penjaga grup

`.guard` membuka panel untuk grup itu. Kamu harus admin dengan hak hapus pesan dan ban. Admin dan sudo user
tidak pernah terkena.

- `.antiflood 6/8 aksi mute 1h`: lebih dari 6 pesan dalam 8 detik. Album dihitung satu pesan.
- `.blacklist judi, slot aksi warn`: berlaku juga untuk pesan yang diedit belakangan
- `.cleanservice on`: hapus pesan join, keluar dan pin
- `.antispam on` (atau `on kick`, `on mute 1d`): anggota baru yang terdaftar sebagai spammer langsung
  ditolak. Sumbernya LoLs, ditambah CAS kalau `cas_key` diisi di config. ID anggota baru dikirim ke
  layanan itu. Kalau keduanya tidak menjawab, orangnya tetap boleh masuk. `.antispam cek @user` memeriksa
  satu orang, `.antispam izinkan @user` untuk yang salah terdaftar.
- `.captcha on 3m`: anggota baru dibisukan sampai menekan gambar yang diminta. Salah dua kali atau
  waktunya habis berarti dikeluarkan, tapi boleh gabung lagi. Yang ditambahkan admin langsung lolos, dan
  admin bisa menekan "Loloskan". Sambutan dikirim setelah lolos. Butuh bot asisten, dan grupnya harus
  mengizinkan pesan inline.
- `.fsub @channel`: anggota harus gabung dulu sebelum bisa menulis (kamu harus admin di channel itu)
- `.nightmode 23:00 06:00`: tutup grup tiap malam, lalu kembalikan izin semula. Di VPS isi `timezone`
  di config, karena jam sistemnya biasanya UTC.
- `.setwelcome Halo {name}, selamat datang di {chat}`: tombol dan media bisa dipakai. Maksimal 5
  sambutan per menit. Di grup besar Telegram tidak mengirim pesan join, jadi sambutan tidak muncul.
- `.gban`, `.gmute`, `.gkick`: berlaku di semua grup yang kamu kelola. Orang di daftar gban atau gmute
  juga ditindak begitu muncul di grupmu yang lain.

Aksi: `hapus`, `warn`, `mute`, `mute 1h`, `kick`, `ban`.

## Asisten pribadi

- `.taglog on`: mention dan reply ke kamu dari semua grup dicatat di chat log, lengkap dengan pengirim,
  waktu, pesanmu yang dibalas, dan tombol untuk membuka pesannya, menandai dibaca, atau membisukan grup
  itu. `.taglog sini` mengecualikan satu grup.
- `.remind 10m minum obat`, atau reply `.remind besok 08:00`. Dikirim lewat PM bot asisten dengan tombol
  tunda. **Tekan Start di bot itu sekali.** Tanpa bot, pengingat masuk ke Saved Messages sebagai pesan
  terjadwal, karena hanya itu yang memunculkan notifikasi.
- `.schedule 2h Halo`: dijaga oleh Telegram, jadi tetap terkirim walaupun bot mati.
  `.schedule tiap senin 9:00 ...` dikirim oleh bot, paling sering tiap jam.
- `.autoname ⏰ {jam}` (nama belakang) dan `.autobio {hari}, {tanggal}`: diperbarui tiap 10 menit.
  `off` mengembalikan aslinya.
- `.snip rek 123-456`, lalu tulis `$rek` di pesan mana pun
- Bisikan: ketik `@bot_asisten w @user pesan` di chat mana pun, lalu pilih hasilnya. `.wspr` juga bisa,
  tapi command-nya sempat terlihat sebelum terhapus. Maksimal 190 karakter, berlaku 7 hari.

Format waktu: `10m` `1h30m` `18:30` `besok 08:00` `lusa` `senin 9:00` `25-12 07:00` `tiap hari 07:00`
`tiap senin 9:00` `tiap 2h`. Di VPS isi `timezone` di config.

## Chat log

Ringkasan AFK, catatan blokir, backup, `.logs`, dan salinan media untuk notes disimpan di channel privat
"Ferrobot Log", yang dibuat otomatis saat pertama dibutuhkan. Ganti dengan `.logchat sini`,
`.logchat saved`, atau `.logchat baru`. Menghapus channel itu ikut menghapus media notes.

### Update

- `.update` mengecek rilis terbaru, `.update pasang` mengunduh, memasang dan memulai ulang.
  `.update kabari on` memberi tahu kalau ada versi baru, dicek sekali sehari.
- File yang diunduh dicocokkan dengan checksum dari GitHub dan dicoba dulu sebelum dipasang.
- Versi baru harus tersambung dan berjalan 20 detik. Kalau gagal, versi lama dipasang dan dijalankan
  lagi, dan sebabnya dikabarkan. `.update balik` kembali ke versi sebelumnya kapan saja.
- Akun yang menjalankan bot harus boleh menulis di folder programnya. `ferrobot install` mengaturnya.
- Rilis dibuat sendiri oleh GitHub Actions kalau `version` di `Cargo.toml` naik dan masuk ke branch
  `main`. Push lain hanya menjalankan clippy dan tes; binary bisa juga dibuat manual lewat tombol
  *Run workflow*. Untuk fork, isi `update_repo` di config.
- Siapa pun yang bisa push ke repo itu bisa menjalankan program di mesin bot. Jaga akun GitHub-nya
  dengan 2FA.

### Kalau jaringan bermasalah

- Belum ada jaringan saat bot menyala: bot menunggu dan mencoba lagi, tidak berhenti.
- Koneksi putus: disambung lagi sendiri. Kalau koneksinya mati tanpa pemberitahuan, misalnya HP pindah dari
  Wi-Fi ke data, bot menyadarinya dalam sekitar satu menit.
- Kesalahan di satu command atau plugin tidak menghentikan yang lain. Rinciannya ada di `.logs`.

### Program pendukung

ffmpeg, yt-dlp, Deno, tesseract, Poppler dan espeak-ng dipasang sendiri: satu menit setelah bot menyala,
lalu dicek sekali sehari. Hasilnya ditulis di chat log. `.deps` menampilkan keadaannya, `.deps pasang`
memasang sekarang juga, dan `.deps auto off` mematikan pemasangan otomatis.

| Bot berjalan di | Yang dipasang sendiri |
| --- | --- |
| Linux sebagai root, atau dengan sudo tanpa password | semuanya, lewat apt, dnf, pacman atau apk |
| Linux sebagai user biasa | yt-dlp, Deno dan ffmpeg, ke `data/bin`. Sisanya: `.deps` menuliskan perintahnya |
| Termux | semuanya, lewat `pkg` |
| Termux sebagai root | tidak ada, karena `pkg` menolak root |

- yt-dlp dan Deno diambil dari rilis GitHub resminya, ffmpeg dari build proyek yt-dlp. Checksum-nya dicek,
  dan programnya dicoba dulu sebelum dipakai. yt-dlp di `data/bin` diperbarui begitu ada
  rilis baru.
- `ferrobot install` memasang tesseract, Poppler, ffmpeg dan espeak-ng sekalian, karena service-nya berjalan
  sebagai user biasa dan tidak bisa memasangnya sendiri.

### Status dan backup otomatis

- `.status` memeriksa koneksi, bot asisten, RAM, disk, ffmpeg, yt-dlp, cookies, tesseract dan backup,
  lalu menyebutkan apa yang perlu dibenahi.
- Dengan bot asisten, `.status` dan `.sysinfo` tampil sebagai tabel dengan bagian yang bisa dilipat.
- `.sysinfo` (atau `.sys`) menampilkan perangkat, OS, CPU, suhu, RAM, swap, disk, baterai dan jaringan.
  `.sysinfo proses` menampilkan proses terberat. Yang tidak bisa dibaca tidak ditampilkan: Android tanpa
  root menyembunyikan pemakaian CPU dan proses lain. IP dan hostname sengaja tidak ditampilkan.
- `.speedtest` mengukur ping, unduhan dan unggahan lewat server Cloudflare, tanpa program tambahan.
  Paling banyak 200 MB; `.speedtest ringan` paling banyak 20 MB.
- `.backup auto tiap hari 03:00` (atau `on`, `tiap 12h`, `tiap senin 04:00`, `off`) mengirim backup ke
  chat log. 7 yang terakhir disimpan, dan dilewati kalau tidak ada perubahan. Backup manual dengan
  `.backup` tidak pernah dihapus.
- Backup berisi notes, filter, pengaturan dan script. **Tidak** berisi login Telegram, cookies,
  `config.toml`, atau isi file: media notes tetap ada di chat log.

## AFK

- `.afk`, `.afk rapat`, `.afk 2h tidur` (mati sendiri setelah 2 jam), atau reply ke foto/sticker
  untuk melampirkannya.
- Menjawab PM dan mention di grup, sekali per orang tiap 5 menit. Bot dan akun resmi dilewati.
- Berhenti saat kamu menulis pesan biasa di chat mana pun selain Saved Messages. Command tidak
  menghentikannya. Ringkasan siapa saja yang mencari kamu dikirim ke chat log.
- `.afkset pm off`, `.afkset grup off`, `.afkset jeda 10m`

## PM permit

- `.pmpermit on` menyaring PM orang tak dikenal: tiap pesan dijawab peringatan dengan hitungan,
  lalu orangnya diblokir setelah melewati batas (default 5).
- Langsung lolos: kontak, bot, akun resmi, dan orang yang pernah kamu kirimi pesan. Membalas
  seseorang juga dihitung sebagai izin.
- `.pmpermit` di dalam PM menunjukkan status orang itu dan alasannya.
- `.da` memaksa seseorang disaring walaupun kontak, `.a` mengizinkannya.
- `.pmpermit limit 3`, `.pmpermit blokir off` (diam saja setelah batas), `.pmpermit kontak off`,
  `.pmpermit riwayat off`
- `.setpm Halo {name}, pesan {count}/{limit}` mengganti teksnya, `.setpm reset` mengembalikannya.

## Sticker

- Reply `.kangpack` ke sticker untuk menyalin seluruh pack-nya
- Reply `.kang` atau `.kang 😂` ke sticker, foto, GIF atau video. Pack dibuat otomatis, dan pack baru
  dimulai kalau yang lama penuh.
- GIF dan video butuh `ffmpeg` dengan libvpx-vp9 di mesin bot. Yang lain tidak.
- `.pack`, `.pack judul Koleksi Pew`, `.pack baru`, `.unkang`, `.getsticker`

## Gambar, video dan audio

- `.q`: sticker kutipan dari pesan yang di-reply, dengan foto profil dan pesan yang dibalas. `.q 3`
  mengambil tiga pesan, `.q foto` mengirim PNG. Digambar di mesin bot, tidak lewat layanan luar.
- `.meme atas | bawah`, `.qr teks`, dan reply `.qr` ke gambar untuk membacanya
- `.trim 0:10 1:25`, `.compress kecil`, `.audio`, `.voice`, `.gif`, `.bulat`, `.frame 0:05`,
  `.mediainfo`: butuh `ffmpeg` dan `ffprobe` dengan libx264, libmp3lame dan libopus. Bisa dibatalkan
  dengan `.cancel`.

Emoji berwarna dan huruf seperti Arab atau Mandarin di `.q` memakai font mesin. Di Ubuntu:
`apt install fonts-noto-color-emoji fonts-noto-core fonts-noto-cjk`. Tanpa itu emoji tampil hitam-putih dan huruf-huruf tersebut kosong.
Font bawaan di `assets/` (Open Sans, Noto Emoji) berlisensi OFL.

### Teks dari gambar, dan ZIP

- `.ocr`: ambil teks dari gambar yang di-reply. Memakai tesseract di mesin bot
  (`apt install tesseract-ocr tesseract-ocr-ind`, di Termux `pkg install tesseract`), jadi gambarnya
  tidak dikirim ke layanan lain. Bahasa lain: `.ocr jpn`, `.ocr ara+eng`, sesuai data yang terpasang.
- `.zip [nama]` (reply ke file atau album), `.zip <path>` untuk folder di mesin bot
- `.unzip` mengekstrak ke folder downloads, `.unzip kirim` mengirim isinya ke chat. ZIP bersandi:
  `.unzip <sandi>`

### PDF dan teks ke suara

- `.pdf [nama]` (reply foto atau album): jadikan PDF
- Reply ke PDF: `.pdf` untuk info, `.pdf teks [2-5]`, `.pdf foto [1-3]`, `.pdf ambil 2-5,8`
- `.pdf gabung`: reply ke PDF pertama. Semua PDF di chat itu dari situ sampai command-nya disatukan,
  sampai 20.
- Selain foto ke PDF, semuanya butuh Poppler: `apt install poppler-utils`, di Termux `pkg install poppler`.
- `.tts <teks>` atau reply: jadi pesan suara. `.tts -en -cowok good morning`. Butuh ffmpeg dan salah
  satu dari:
  - `pip install edge-tts`: terdengar alami, ada bahasa Jawa dan Sunda. **Teksnya dikirim ke Microsoft.**
  - `apt install espeak-ng`: offline, terdengar seperti robot, tanpa Jawa dan Sunda.

  Kalau dua-duanya terpasang, yang dipakai edge-tts. Ubah dengan `tts` di config.

## Internet

- `.cuaca bandung`, `.wiki en rust`, `.kurs 100 usd idr`: tanpa API key (Open-Meteo, Wikipedia,
  Frankfurter)
- `.paste`: ke paste.rs. **Siapa pun yang punya link bisa membacanya.**
- `.web https://…/file.zip`: unduh ke folder downloads, lalu `.ul` untuk mengirim
- `.rss https://…/feed` di chat tujuan: artikel baru dikirim ke sana, dicek tiap 15 menit
- `.ai`: isi bagian `[ai]` di config dengan layanan yang kompatibel dengan API OpenAI, atau model lokal.
  Pertanyaan dan pesan yang di-reply dikirim ke layanan itu.
- `.rich`: pesan dengan judul, tabel, daftar centang, dan kutipan, ditulis dalam Markdown.
  Jawaban `.ai` yang memuat judul atau tabel, atau yang sangat panjang, juga memakainya. Dikirim
  langsung dari akunmu kalau Telegram Premium, kalau tidak lewat bot asisten. Kalau keduanya tidak
  bisa, isinya tampil sebagai teks biasa.
- `web_proxy` mengarahkan semua ini lewat proxy. `proxy` tetap khusus Telegram.

### yt-dlp

`.yt <link atau judul>`, `.yt 480 …`, `.song …`, `.yts <judul>`. Yang dibutuhkan:
yt-dlp, ffmpeg, dan Deno 2.3+ atau Node 22+ untuk YouTube. Semuanya dipasang sendiri, lihat
"Program pendukung".

**Cookies**, kalau situsnya minta login:

1. Pakai **akun Google cadangan**. Menurut dokumentasi yt-dlp, akun yang dipakai bisa diblokir YouTube.
2. Buka jendela incognito, login ke YouTube, lalu buka `youtube.com/robots.txt` di tab yang sama. Tidak
   boleh ada tab incognito lain.
3. Ekspor cookies `youtube.com` ke `cookies.txt` dengan ekstensi "Get cookies.txt LOCALLY" (Chrome) atau
   "cookies.txt" (Firefox). Hindari "Get cookies.txt" tanpa LOCALLY, yang pernah dilaporkan sebagai malware.
4. Tutup jendela incognito itu, supaya cookies-nya tidak diganti YouTube.
5. Salin filenya ke `data/ytdlp-cookies.txt` di mesin bot. Atau kirim ke Saved Messages lalu reply
   `.ytcookies`; bot menghapus pesannya setelah tersimpan.

File itu setara dengan password: siapa pun yang memegangnya bisa masuk ke akun tersebut.

## Plugin tanpa compile ulang

Taruh file [Rhai](https://rhai.rs/book/) di `data/scripts/`, lalu `.reload`. Atau kirim filenya ke
Telegram, reply dengan `.install`. `halo.rhai` menjadi command `.halo`:

```rust
//! Sapa seseorang
fn run(ctx) {
    `Halo ${ctx.args}!`
}
```

- `ctx`: `args`, `reply`, `reply_name`, `chat`, `chat_id`, `me`
- Data dan teks: `store_get(k)`, `store_set(k, v)`, `rand(a, b)`, `now()`, `date("%d-%m-%Y")`, `esc(s)`,
  `s.split_first()`, `number(s)` (`()` kalau bukan angka), `b64(s)`, `unb64(s)`, `hex(s)`, `unhex(s)`
- Selama berjalan: `edit("50%")` mengubah pesannya, `sleep(ms)` menunggu
- Internet: `http_json(url, #{ q: "x" })` dan `http_text(url)`. Situsnya harus disebut di atas script.
  `http_json(url, #{}, 404)` tetap memberikan jawabannya kalau server membalas 404
- Return teks biasa, `#{ html: "<b>…</b>" }`, atau tidak sama sekali (command dihapus). `throw "pesan"`
  menampilkan kesalahan; perintah yang ditulis `` `.begini` `` tampil dengan prefix-mu

```rust
//! Info repo GitHub
//! internet: api.github.com
fn run(ctx) {
    let r = http_json(`https://api.github.com/repos/${ctx.args}`);
    `⭐ ${r.stargazers_count}`
}
```

`.paket` menampilkan script yang ikut di dalam program, `.paket font azan` atau `.paket semua`
memasangnya, dan `.paket perbarui` mengganti yang terpasang dengan versi terbaru (versi lamanya
disimpan dengan akhiran `.bak`). Kodenya ada di `scripts/` sebagai contoh.

Script tidak punya akses file atau shell. Internet hanya ke situs yang disebutnya, lewat HTTPS, dan
`.install` menampilkan daftarnya. Script bisa membaca pesan yang kamu reply, jadi periksa dulu script
buatan orang lain yang memakai internet. Satu kali jalan dibatasi 2 menit, 10 permintaan dan 40 edit.

## Plugin native

Buat `src/plugins/nama.rs`, lalu daftarkan di `all()` dalam `src/plugins/mod.rs`:

```rust
pub struct Halo;

impl Plugin for Halo {
    fn name(&self) -> &'static str { "halo" }
    fn commands(&self) -> Vec<Command> {
        vec![cmd!(Owner, ["halo"], "[nama]", "Menyapa", halo)]
    }
}

async fn halo(c: &Ctx) -> Result<()> {
    c.say(format!("Halo {}", esc(&c.args))).await
}
```

### Tampilan (`src/ui`)

`Text` menyusun pesan dan meng-escape isinya, `Keyboard` menyusun tombol, `View` menggabungkan
keduanya. `c.show(view)` memilih tombol sungguhan atau teks biasa sesuai keadaan.

```rust
fn lampu(app: &App) -> View {
    let on = app.store.get("lampu", "on").unwrap_or(false);
    let text = Text::new().title("💡 Lampu").field("Status", if on { "nyala" } else { "mati" });
    let keys = Keyboard::new().row([Button::toggle("Lampu", on, "lampu", "ganti")]).close();
    View::new(text).keys(keys)
}

// di impl Plugin:
fn actions(&self) -> Vec<(&'static str, ActionFn)> {
    vec![action!("lampu", tekan)]
}

async fn tekan(p: &Press) -> Result<Answer> {
    let on: bool = p.app.store.get("lampu", "on").unwrap_or(false);
    p.app.store.set("lampu", "on", &!on)?;
    Ok(Answer::View(lampu(&p.app)))      // atau Answer::Toast("...".into())
}
```

- `Text`: `title` `section` `line` `field` `field_opt` `item(s)` `numbered` `switch` `table` `bar` `pre`
  `hint` `when`; potongan: `b` `i` `code` `link` `raw`
- `Keyboard`: `row` `grid(kolom, ..)` `pager` `back` `close`
- `View::paged` membagi teks panjang menjadi halaman dengan tombol ◀️ ▶️
- Data satu tombol maksimal 64 byte
- Tombol yang boleh ditekan orang lain didaftarkan di `public_actions` (contoh: `whisper.rs`)

Untuk bereaksi ke pesan biasa, tambahkan `on_message` (contoh: `afk.rs`). `on_edit` dipanggil untuk pesan
orang lain yang diedit, dan `on_tick` tiap 5 detik untuk pekerjaan berjadwal (contoh: `nightmode.rs`).
`src/groups.rs` berisi pengecekan admin, keanggotaan, dan tindakan (`Punish`). API MTProto mentah tersedia
lewat `c.app.client.invoke(&tl::functions::…)`. `src/when.rs` membaca waktu, dan `App::notify` memunculkan notifikasi untukmu. Pesan yang dikirim bot atas inisiatif sendiri harus
lewat `App::send`, supaya tidak terbaca sebagai command. Untuk data pengirim pakai `App::sender`, bukan
`msg.sender()`: di PM, Telegram sering tidak menyertakannya.

## Tes
`cargo test` juga menjalankan bot utuh terhadap server Telegram tiruan (`src/testserver.rs`), dengan
enkripsi MTProto sungguhan lewat koneksi lokal. Tesnya lebih banyak menunggu daripada menghitung, jadi
`RUST_TEST_THREADS=16 cargo test` jauh lebih cepat.

## Keamanan

- `data/session.json` dan `data/ytdlp-cookies.txt` adalah akses penuh ke akunmu. Jangan dibagikan atau
  di-commit.
- `enable_shell = true` berarti siapa pun yang menguasai akun Telegram-mu bisa menjalankan perintah
  di mesin ini.
- Sudo user bisa memakai command moderasi di semua grup tempat kamu admin. Mereka tidak bisa memakai
  shell, script, file atau pengaturan.
- Pesan forward dan hasil inline bot tidak pernah dijalankan sebagai command.
- Akun yang dipakai untuk spam atau mass-DM bisa dibatasi Telegram.

## Deploy

**VPS**: `sudo ./ferrobot install`, lihat [Pasang ke sistem](#pasang-ke-sistem-vps).

**Android (aarch64)**: workflow `.github/workflows/build.yml` menghasilkan binary
`aarch64-linux-android`. NDK dipakai sebagai linker dan untuk mengompilasi `ring`. Untuk proxy, pakai alamat IP, bukan domain,
karena Android tidak punya `/etc/resolv.conf`.
