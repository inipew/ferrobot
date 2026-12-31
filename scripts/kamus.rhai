//! Arti kata bahasa Inggris: .kamus serendipity, atau reply
//! internet: api.dictionaryapi.dev
fn run(ctx) {
    let word = (if ctx.args != "" { ctx.args } else { ctx.reply }).to_lower();
    word.trim();
    if word == "" || word.len() > 40 { throw "tulis satu kata bahasa Inggris"; }
    for c in word.chars() {
        if !"abcdefghijklmnopqrstuvwxyz-'".contains(c) { throw "tulis satu kata bahasa Inggris"; }
    }
    let r = http_json(`https://api.dictionaryapi.dev/api/v2/entries/en/${word}`);
    let e = r[0];
    let out = `<b>📖 ${esc(e.word)}</b>`;
    if e.phonetic != () { out += ` <code>${esc(e.phonetic)}</code>`; }
    for m in e.meanings {
        out += "\n\n" + `<i>${esc(m.partOfSpeech)}</i>`;
        let n = 0;
        for d in m.definitions {
            n += 1;
            if n > 3 { break; }
            out += "\n" + `${n}. ${esc(d.definition)}`;
            if d.example != () { out += "\n" + `   <i>${esc(d.example)}</i>`; }
        }
    }
    #{ html: out }
}
