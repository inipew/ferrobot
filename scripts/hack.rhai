//! Pura-pura meretas orang yang di-reply. Hanya lelucon, tidak melakukan apa pun
fn run(ctx) {
    let who = if ctx.reply_name != "" { ctx.reply_name } else if ctx.args != "" { ctx.args } else { "tetangga" };
    let steps = ["Mencari sandi Wi-Fi", "Menebak PIN: 1234", "Membuka folder rahasia", "Menemukan 4.812 meme",
        "Mengunduh riwayat pencarian", "Menghapus jejak"];
    let n = 0;
    for s in steps {
        n += 1;
        let done = n * 100 / steps.len();
        let bar = "";
        for i in 0..10 { bar += if i * 10 < done { "▰" } else { "▱" }; }
        edit(`💻 ${s}…
${bar} ${done}%`);
        sleep(600);
    }
    `✅ ${who} berhasil "diretas".
Hasil: ternyata dia masih utang gorengan.

(cuma bercanda)`
}
