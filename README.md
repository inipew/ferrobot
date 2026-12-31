# 🦀 Ferrobot

Userbot Telegram dengan Rust murni, langsung di atas MTProto lewat
[grammers](https://crates.io/crates/grammers-client). Tanpa TDLib, Python, SQLite atau kode C lain.

## Mulai

1. Ambil `api_id` dan `api_hash` di <https://my.telegram.org/apps>.
2. Siapkan config, lalu login:

```sh
cp config.example.toml config.toml   # isi api_id dan api_hash
cargo build --release
./target/release/ferrobot login      # nomor, kode, password 2FA
./target/release/ferrobot            # jalankan
```

Kirim `.ping` di chat mana pun. `.help` menampilkan semua command, `.help ban` detailnya.

`TG_API_ID`, `TG_API_HASH` dan `FERROBOT_PROXY` menimpa isi config. Log lebih detail:
`RUST_LOG=debug`.

## Command

| Plugin | Command |
| --- | --- |
| core | `help` `ping` `alive` `sudo` `restart` `shutdown` |
| admin | `ban` `unban` `kick` `mute` `unmute` `promote` `demote` `admins` `pin` `unpin` `del` `purge` `purgeme` |
| notes | `save` `get` `notes` `clear`, atau cukup kirim `#nama` |
| filters | `filter` `filters` `stop` |
| afk | `afk` |
| pmpermit | `pmpermit` `approve` `disapprove` `block` `unblock` |
| files | `dl` `ul` |
| misc | `id` `whois` `tr` `react` `fsave` |
| scripts | `eval` `install` `uninstall` `reload` |
| shell | `sh` (mati secara default) |

Target bisa lewat reply, `@username`, atau ID. Durasi: `30m`, `2h`, `7d`.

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
- Fungsi tambahan: `store_get(k)`, `store_set(k, v)`, `rand(a, b)`, `now()`, `esc(s)`
- Return teks biasa, `#{ html: "<b>…</b>" }`, atau tidak sama sekali (command dihapus)

Script tidak punya akses file, jaringan atau shell, dan dihentikan kalau berputar terlalu lama.
Contoh ada di `scripts/`.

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

Untuk bereaksi ke pesan biasa, tambahkan `on_message` (contoh: `afk.rs`). API MTProto mentah tersedia
lewat `c.app.client.invoke(&tl::functions::…)`. Pesan yang dikirim bot atas inisiatif sendiri harus
lewat `App::send`, supaya tidak terbaca sebagai command.

## Keamanan

- `data/session.json` adalah akses penuh ke akunmu. Jangan dibagikan atau di-commit.
- `enable_shell = true` berarti siapa pun yang menguasai akun Telegram-mu bisa menjalankan perintah
  di mesin ini.
- Sudo user bisa memakai command moderasi di semua grup tempat kamu admin. Mereka tidak bisa memakai
  shell, script, file atau pengaturan.
- Pesan forward dan hasil inline bot tidak pernah dijalankan sebagai command.
- Akun yang dipakai untuk spam atau mass-DM bisa dibatasi Telegram.

## Deploy

**VPS**: salin binary dan `config.toml` ke `/opt/ferrobot`, buat user `ferrobot` sebagai pemilik folder
itu, login sekali sebagai user tersebut, lalu pasang `deploy/ferrobot.service`.

**Android (aarch64)**: workflow `.github/workflows/build.yml` menghasilkan binary
`aarch64-linux-android`. NDK hanya dipakai sebagai linker. Untuk proxy, pakai alamat IP, bukan domain,
karena Android tidak punya `/etc/resolv.conf`.
