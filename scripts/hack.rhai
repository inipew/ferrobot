//! Pura-pura meretas orang yang dibalas. Hanya lelucon, tidak melakukan apa pun
fn run(ctx) {
    let who = if ctx.reply_name != "" { ctx.reply_name } else if ctx.args != "" { ctx.args } else { "Tetangga" };
    let steps = ["Mencari kata sandi Wi-Fi", "Menebak PIN: 1234", "Membuka folder rahasia", "Menemukan 4.812 meme",
        "Mengunduh riwayat pencarian", "Menghapus jejak"];
    let n = 0;
    for s in steps {
        n += 1;
        let done = n * 100 / steps.len();
        let bar = "";
        for i in 0..10 { bar += if i * 10 < done { "▰" } else { "▱" }; }
        // Edits wait for each other, so there is no need to sleep.
        edit(`💻 ${s}…
${bar} ${done}%`);
    }
    `✅ ${who} berhasil "diretas".
Hasilnya: ternyata dia masih punya utang gorengan.

(Cuma bercanda.)`
}
