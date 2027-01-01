//! Cari arti kata bahasa Inggris, misalnya `.kamus serendipity`
//! internet: api.dictionaryapi.dev
fn run(ctx) {
    let word = (if ctx.args != "" { ctx.args } else { ctx.reply }).to_lower();
    word.trim();
    let bad = "tulis satu kata bahasa Inggris. Contoh: `.kamus serendipity`";
    if word == "" || word.len() > 40 { throw bad; }
    for c in word.chars() {
        if !"abcdefghijklmnopqrstuvwxyz-'".contains(c) { throw bad; }
    }
    let r = http_json(`https://api.dictionaryapi.dev/api/v2/entries/en/${word}`, #{}, 404);
    if type_of(r) != "array" || r.is_empty() { throw `tidak ada arti untuk "${word}". Periksa ejaannya`; }
    let e = r[0];
    let out = `<b>📖 ${esc(e.word ?? word)}</b>`;
    if (e.phonetic ?? "") != "" { out += ` <code>${esc(e.phonetic)}</code>`; }
    for m in e.meanings ?? [] {
        out += "\n\n" + `<i>${esc(m.partOfSpeech ?? "")}</i>`;
        let n = 0;
        for d in m.definitions ?? [] {
            n += 1;
            if n > 3 { break; }
            out += "\n" + `${n}. ${esc(d.definition)}`;
            if (d.example ?? "") != "" { out += "\n" + `   <i>${esc(d.example)}</i>`; }
        }
    }
    #{ html: out }
}
