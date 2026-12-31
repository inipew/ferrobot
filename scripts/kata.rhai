//! Hitung kata, huruf dan kata yang paling sering: .kata <teks>, atau reply
fn run(ctx) {
    let text = if ctx.args != "" { ctx.args } else { ctx.reply };
    if text == "" { throw "tulis teksnya, atau reply ke sebuah pesan"; }
    let words = text.split();
    let count = #{};
    for w in words {
        let w = w.to_lower();
        for sign in [".", ",", "!", "?", ":", ";", "\"", "(", ")"] { w.replace(sign, ""); }
        if w.len() > 2 { count[w] = (count[w] ?? 0) + 1; }
    }
    let top = [];
    for w in count.keys() { if count[w] > 1 { top.push([w, count[w]]); } }
    top.sort(|a, b| b[1] - a[1]);
    let out = `<b>🔤 Hitungan</b>
Kata: ${words.len()}
Huruf: ${text.len()}
Baris: ${text.split("\n").len()}`;
    // About 200 words per minute.
    out += "\n" + `Waktu baca: ± ${(words.len() + 199) / 200} menit`;
    if !top.is_empty() {
        out += "\n\n<b>Paling sering</b>";
        for i in 0..min(5, top.len()) { out += "\n" + `${esc(top[i][0])}: ${top[i][1]}×`; }
    }
    #{ html: out }
}
