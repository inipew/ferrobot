//! Cari info anime, misalnya `.anime frieren`
//! internet: api.jikan.moe
fn run(ctx) {
    if ctx.args == "" { throw "judulnya belum ditulis. Contoh: `.anime frieren`"; }
    let r = http_json("https://api.jikan.moe/v4/anime", #{ q: ctx.args, limit: 1, sfw: "true" });
    let found = r.data ?? [];
    if found.is_empty() { throw `tidak ada anime berjudul "${ctx.args}"`; }
    let a = found[0];
    let out = `<b><a href="${esc(a.url)}">${esc(a.title)}</a></b>`;
    if (a.title_english ?? a.title) != a.title { out += "\n" + `${esc(a.title_english)}`; }
    let genres = "";
    for g in a.genres ?? [] { genres += if genres == "" { g.name } else { ", " + g.name }; }
    let status = switch a.status {
        "Finished Airing" => "Tamat",
        "Currently Airing" => "Sedang tayang",
        "Not yet aired" => "Belum tayang",
        _ => a.status ?? "Tidak diketahui"
    };
    out += "\n";
    if a.type != () { out += "\n" + `Jenis: ${esc(a.type)}`; }
    if a.episodes != () { out += "\n" + `Episode: ${a.episodes}`; }
    out += "\n" + `Status: ${esc(status)}`;
    if a.score != () { out += "\n" + `Skor: ${a.score}`; }
    if a.year != () { out += "\n" + `Tahun: ${a.year}`; }
    if genres != "" { out += "\n" + `Genre: ${esc(genres)}`; }
    if (a.synopsis ?? "") != "" {
        let s = a.synopsis;
        if s.len() > 500 { s = s.sub_string(0, 500) + "…"; }
        out += "\n\n" + `${esc(s)}`;
    }
    #{ html: out }
}
