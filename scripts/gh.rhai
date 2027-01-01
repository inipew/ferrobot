//! Lihat info repo atau akun GitHub, misalnya `.gh rust-lang/rust`
//! internet: api.github.com
fn run(ctx) {
    let bad = "tulis nama akun, atau pemilik dan nama reponya. Contoh: `.gh rust-lang/rust`";
    let what = ctx.args + "";
    for start in ["https://", "http://", "www.", "github.com/"] {
        if what.starts_with(start) { what = what.sub_string(start.len()); }
    }
    for c in what.chars() {
        if !"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_./".contains(c) { throw bad; }
    }
    // Links often point further down, as in owner/repo/issues.
    let p = [];
    for x in what.split("/") { if x != "" { p.push(x); } }
    if p.is_empty() || what.contains("..") { throw bad; }
    if p.len() == 1 {
        let u = http_json(`https://api.github.com/users/${p[0]}`, #{}, 404);
        if u.login == () { throw `tidak ada akun GitHub bernama ${p[0]}`; }
        let out = `<b>${esc(u.name ?? u.login)}</b> (<a href="${esc(u.html_url)}">${esc(u.login)}</a>)`;
        if (u.bio ?? "") != "" { out += "\n" + `${esc(u.bio)}`; }
        return #{ html: `${out}

Repo: ${u.public_repos}
Pengikut: ${u.followers}
Bergabung: ${u.created_at.sub_string(0, 10)}` };
    }
    let r = http_json(`https://api.github.com/repos/${p[0]}/${p[1]}`, #{}, 404);
    if r.full_name == () { throw `repo ${p[0]}/${p[1]} tidak ditemukan. Mungkin namanya salah, atau reponya privat`; }
    let out = `<b><a href="${esc(r.html_url)}">${esc(r.full_name)}</a></b>`;
    if (r.description ?? "") != "" { out += "\n" + `${esc(r.description)}`; }
    if r.archived == true { out += "\n<i>Repo ini sudah diarsipkan.</i>"; }
    out += "\n\n" + `⭐ ${r.stargazers_count} · 🍴 ${r.forks_count} · ${r.open_issues_count} isu dan PR terbuka`;
    if r.language != () { out += "\n" + `Bahasa: ${esc(r.language)}`; }
    let license = r?.license?.spdx_id;
    // What GitHub calls a license that it does not recognize.
    if license != () && license != "NOASSERTION" { out += "\n" + `Lisensi: ${esc(license)}`; }
    if r.pushed_at != () { out += "\n" + `Push terakhir: ${r.pushed_at.sub_string(0, 10)}`; }
    #{ html: out }
}
