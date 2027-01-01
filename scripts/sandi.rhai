//! Encode dan decode: .sandi b64|hex|rot13 <teks>, .sandi buka b64|hex <teks>. Bisa dari reply. Ini bukan enkripsi
fn rot13(text) {
    let out = "";
    for c in text.chars() {
        let n = c.to_int();
        out += if n >= 65 && n <= 90 { ((n - 52) % 26 + 65).to_char() }
            else if n >= 97 && n <= 122 { ((n - 84) % 26 + 97).to_char() }
            else { c };
    }
    out
}
fn run(ctx) {
    let words = ctx.args.split_first();
    let open = words[0] == "buka";
    if open { words = words[1].split_first(); }
    let kind = words[0];
    let text = if words[1] != "" { words[1] } else { ctx.reply };
    if kind != "" && text == "" { throw "tulis teksnya, atau reply ke sebuah pesan"; }
    let out = switch kind {
        "b64" => if open { unb64(text) } else { b64(text) },
        "hex" => if open { unhex(text) } else { hex(text) },
        "rot13" => rot13(text),
        _ => throw "jenisnya belum ditulis. Contoh: sandi b64 halo, sandi rot13 halo, atau sandi buka b64 aGFsbw=="
    };
    #{ html: `<code>${esc(out)}</code>` }
}
