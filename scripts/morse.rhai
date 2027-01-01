//! Ubah teks ke kode Morse, atau sebaliknya
fn table() {
    #{ a: ".-", b: "-...", c: "-.-.", d: "-..", e: ".", f: "..-.", g: "--.", h: "....", i: "..",
       j: ".---", k: "-.-", l: ".-..", m: "--", n: "-.", o: "---", p: ".--.", q: "--.-", r: ".-.",
       s: "...", t: "-", u: "..-", v: "...-", w: ".--", x: "-..-", y: "-.--", z: "--..",
       "0": "-----", "1": ".----", "2": "..---", "3": "...--", "4": "....-", "5": ".....",
       "6": "-....", "7": "--...", "8": "---..", "9": "----.", ".": ".-.-.-", ",": "--..--",
       "?": "..--..", "!": "-.-.--", "/": "-..-.", "-": "-....-", "@": ".--.-." }
}
fn run(ctx) {
    let text = if ctx.args != "" { ctx.args } else { ctx.reply };
    // Phones like to turn dots and dashes into these.
    let plain = text + "";
    for x in [["…", "..."], ["—", "--"], ["–", "-"], ["−", "-"], ["·", "."], ["•", "."]] { plain.replace(x[0], x[1]); }
    plain.trim();
    if plain == "" { throw "teksnya belum ada. Tulis setelah perintahnya, atau balas sebuah pesan"; }
    let t = table();
    let is_morse = true;
    for c in plain.chars() {
        if !".-/ \n".contains(c) { is_morse = false; break; }
    }
    if is_morse {
        let back = #{};
        for k in t.keys() { back[t[k]] = k; }
        plain.replace("\n", " / ");
        let out = [];
        for word in plain.split("/") {
            let letters = "";
            for code in word.split() { letters += back[code] ?? "?"; }
            if letters != "" { out.push(letters); }
        }
        let line = "";
        for w in out { line += if line == "" { w } else { " " + w }; }
        return line;
    }
    let out = "";
    let missing = false;
    for word in text.to_lower().split() {
        let codes = "";
        for c in word.chars() {
            let code = t[c.to_string()];
            if code == () { missing = true; continue; }
            codes += if codes == "" { code } else { " " + code };
        }
        if codes != "" { out += if out == "" { codes } else { " / " + codes }; }
    }
    if out == "" { throw "tidak ada huruf atau angka yang punya kode Morse di teks itu"; }
    let note = if missing { "\n<i>Karakter tanpa kode Morse dilewati.</i>" } else { "" };
    #{ html: `<code>${esc(out)}</code>${note}` }
}
