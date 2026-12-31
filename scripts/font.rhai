//! Ubah gaya huruf: .font [gaya] <teks>, atau reply. Tanpa gaya: contoh semuanya
fn style(text, upper, lower, digit) {
    let out = "";
    for c in text.chars() {
        let n = c.to_int();
        out += if n >= 65 && n <= 90 { (upper + n - 65).to_char() }
            else if n >= 97 && n <= 122 { (lower + n - 97).to_char() }
            else if digit > 0 && n >= 48 && n <= 57 { (digit + n - 48).to_char() }
            else { c };
    }
    out
}
fn run(ctx) {
    // Unicode: first capital, small letter and digit of each style.
    let styles = [
        ["tebal", 0x1D5D4, 0x1D5EE, 0x1D7EC], ["serif", 0x1D400, 0x1D41A, 0x1D7CE],
        ["miring", 0x1D608, 0x1D622, 0], ["mesin", 0x1D670, 0x1D68A, 0x1D7F6],
        ["sambung", 0x1D4D0, 0x1D4EA, 0], ["gotik", 0x1D56C, 0x1D586, 0],
        ["bulat", 0x24B6, 0x24D0, 0], ["lebar", 0xFF21, 0xFF41, 0xFF10],
    ];
    let words = ctx.args.split(" ");
    let first = if words.is_empty() { "" } else { words[0].to_lower() };
    for s in styles {
        if s[0] != first { continue; }
        let text = ctx.args.sub_string(first.len());
        text.trim();
        if text == "" { text = ctx.reply; }
        if text == "" { throw "tulis teksnya, atau reply ke sebuah pesan"; }
        return style(text, s[1], s[2], s[3]);
    }
    let text = if ctx.args != "" { ctx.args } else if ctx.reply != "" { ctx.reply } else { "Ferrobot 123" };
    let out = "";
    for s in styles {
        out += `<b>${s[0]}</b>: ${esc(style(text, s[1], s[2], s[3]))}
`;
    }
    #{ html: out }
}
