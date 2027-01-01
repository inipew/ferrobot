//! Hitung kata dan karakter di sebuah teks, beserta kata yang paling sering muncul
fn run(ctx) {
    let text = if ctx.args != "" { ctx.args } else { ctx.reply };
    let words = text.split();
    if words.is_empty() { throw "teksnya belum ada. Tulis setelah perintahnya, atau balas sebuah pesan"; }
    let count = #{};
    for w in words {
        let w = w.to_lower();
        for sign in [".", ",", "!", "?", ":", ";", "\"", "“", "”", "…", "(", ")"] { w.replace(sign, ""); }
        if w.len() > 2 { count[w] = (count[w] ?? 0) + 1; }
    }
    let top = [];
    for w in count.keys() { if count[w] > 1 { top.push([w, count[w]]); } }
    top.sort(|a, b| b[1] - a[1]);
    let bare = text + "";
    for space in [" ", "\n", "\t"] { bare.replace(space, ""); }
    let out = `<b>🔤 Jumlah kata</b>
Kata: ${words.len()}
Karakter: ${text.len()} (${bare.len()} tanpa spasi)
Baris: ${text.split("\n").len()}`;
    // About 200 words per minute.
    out += "\n" + `Waktu baca: sekitar ${(words.len() + 199) / 200} menit`;
    if !top.is_empty() {
        out += "\n\n<b>Paling sering muncul</b>";
        for i in 0..min(5, top.len()) { out += "\n" + `${esc(top[i][0])}: ${top[i][1]}×`; }
    }
    #{ html: out }
}
