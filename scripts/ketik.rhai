//! Efek mengetik: .ketik <teks>
fn run(ctx) {
    let text = ctx.args;
    if text == "" { throw "tulis teksnya"; }
    // At most 12 steps, whatever the length.
    let step = max(1, (text.len() + 11) / 12);
    let n = step;
    while n < text.len() {
        edit(text.sub_string(0, n) + "▌");
        n += step;
    }
    text
}
