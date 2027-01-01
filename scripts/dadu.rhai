//! Lempar dadu. Tulis jumlah sisinya kalau bukan 6, misalnya `.dadu 20`
fn run(ctx) {
    let sides = if ctx.args == "" { 6 } else { number(ctx.args) ?? 0 };
    if sides < 2 || sides > 1000000 { throw "jumlah sisinya harus angka dari 2 sampai 1.000.000. Contoh: `.dadu 20`"; }
    `🎲 ${rand(1, sides)}`
}
