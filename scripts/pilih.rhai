//! Pilihkan satu dari beberapa pilihan, misalnya `.pilih nasi goreng, mi, sate`
fn run(ctx) {
    let all = [];
    for x in ctx.args.split(",") { x.trim(); if x != "" { all.push(x); } }
    if all.len() < 2 { throw "tulis paling sedikit dua pilihan, dipisah koma. Contoh: `.pilih nasi goreng, mi, sate`"; }
    `🎯 ${all[rand(0, all.len() - 1)]}`
}
