//! Lempar dadu: .dadu [jumlah sisi]
fn run(ctx) {
    let sides = 6;
    if ctx.args != "" { sides = parse_int(ctx.args); }
    `🎲 ${rand(1, sides)}`
}
