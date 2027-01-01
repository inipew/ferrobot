//! Ganti kata di pesan yang dibalas, misalnya `.ganti lama | baru`
fn run(ctx) {
    let parts = ctx.args.split("|", 2);
    if parts.len() != 2 || ctx.reply == "" { throw "balas pesannya, lalu tulis kata lama dan kata barunya. Contoh: `.ganti lama | baru`"; }
    let from = parts[0]; let to = parts[1];
    from.trim(); to.trim();
    if from == "" { throw "kata yang mau diganti belum ditulis. Contoh: `.ganti lama | baru`"; }
    if !ctx.reply.contains(from) { throw `"${from}" tidak ada di pesan itu`; }
    let text = ctx.reply;
    text.replace(from, to);
    let rest = text + "";
    rest.trim();
    if rest == "" { throw "tidak ada teks yang tersisa setelah diganti"; }
    text
}
