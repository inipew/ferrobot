//! Cari dan ganti di pesan yang di-reply: .ganti <lama> | <baru>
fn run(ctx) {
    let parts = ctx.args.split("|", 2);
    if parts.len() != 2 || ctx.reply == "" { throw "reply ke sebuah pesan: ganti lama | baru"; }
    let from = parts[0]; let to = parts[1];
    from.trim(); to.trim();
    if from == "" { throw "tulis yang mau diganti"; }
    if !ctx.reply.contains(from) { throw `"${from}" tidak ada di pesan itu`; }
    let text = ctx.reply;
    text.replace(from, to);
    text
}
