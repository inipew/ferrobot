//! Cari anime: .anime frieren
//! internet: api.jikan.moe
fn run(ctx) {
    if ctx.args == "" { throw "tulis judulnya"; }
    let r = http_json("https://api.jikan.moe/v4/anime", #{ q: ctx.args, limit: 1, sfw: "true" });
    if r.data.is_empty() { throw "anime itu tidak ditemukan"; }
    let a = r.data[0];
    let out = `<b><a href="${esc(a.url)}">${esc(a.title)}</a></b>`;
    if a.title_english != () && a.title_english != a.title { out += "\n" + `${esc(a.title_english)}`; }
    let genres = "";
    for g in a.genres { genres += if genres == "" { g.name } else { ", " + g.name }; }
    out += "\n\n" + `Jenis: ${esc(a.type ?? "?")}, ${a.episodes ?? "?"} episode
Status: ${esc(a.status ?? "?")}`;
    out += "\n" + `Skor: ${a.score ?? "-"}
Tahun: ${a.year ?? "-"}
Genre: ${esc(genres)}`;
    if a.synopsis != () {
        let s = a.synopsis;
        if s.len() > 500 { s = s.sub_string(0, 500) + "…"; }
        out += "\n\n" + `${esc(s)}`;
    }
    #{ html: out }
}
