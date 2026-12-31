//! Pilihkan satu: .pilih nasi goreng, mie, sate
fn run(ctx) {
    let all = [];
    for x in ctx.args.split(",") { x.trim(); if x != "" { all.push(x); } }
    if all.len() < 2 { throw "tulis minimal dua pilihan, dipisah koma"; }
    `🎯 ${all[rand(0, all.len() - 1)]}`
}
