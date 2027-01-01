//! Tampilkan teks dengan efek mengetik, misalnya `.ketik halo semua`
fn run(ctx) {
    let text = if ctx.args != "" { ctx.args } else { ctx.reply };
    if text == "" { throw "teksnya belum ada. Tulis setelah perintahnya, atau balas sebuah pesan"; }
    // At most 12 steps, whatever the length.
    let step = max(1, (text.len() + 11) / 12);
    let n = step;
    while n < text.len() {
        edit(text.sub_string(0, n) + "▌");
        n += step;
    }
    text
}
