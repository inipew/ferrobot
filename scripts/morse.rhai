//! Teks ke morse dan sebaliknya: .morse <teks>, atau reply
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
    if text == "" { throw "tulis teksnya, atau reply ke sebuah pesan"; }
    let t = table();
    let is_morse = true;
    for c in text.chars() {
        if !".-/ \n".contains(c) { is_morse = false; break; }
    }
    if is_morse {
        let back = #{};
        for k in t.keys() { back[t[k]] = k; }
        let out = "";
        for word in text.split("/") {
            for code in word.split() { out += back[code] ?? "?"; }
            out += " ";
        }
        out.trim();
        return out;
    }
    let words = [];
    for word in text.to_lower().split() {
        let codes = "";
        for c in word.chars() { codes += (t[c.to_string()] ?? "?") + " "; }
        codes.trim();
        words.push(codes);
    }
    let out = "";
    for w in words { out += if out == "" { w } else { " / " + w }; }
    #{ html: `<code>${esc(out)}</code>` }
}
