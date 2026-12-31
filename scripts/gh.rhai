//! Info GitHub: .gh pemilik/repo, atau .gh nama
//! internet: api.github.com
fn run(ctx) {
    let what = ctx.args;
    what.replace("https://github.com/", "");
    for c in what.chars() {
        if !"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-_./".contains(c) {
            throw "contoh: gh rust-lang/rust";
        }
    }
    let p = what.split("/");
    if what == "" || what.contains("..") || p.len() > 2 { throw "contoh: gh rust-lang/rust"; }
    if p.len() == 1 {
        let u = http_json(`https://api.github.com/users/${p[0]}`);
        let out = `<b>${esc(u.name ?? u.login)}</b> (<a href="${esc(u.html_url)}">${esc(u.login)}</a>)`;
        if u.bio != () { out += "\n" + `${esc(u.bio)}`; }
        return #{ html: `${out}

Repo: ${u.public_repos}
Pengikut: ${u.followers}
Sejak: ${u.created_at.sub_string(0, 10)}` };
    }
    let r = http_json(`https://api.github.com/repos/${p[0]}/${p[1]}`);
    let out = `<b><a href="${esc(r.html_url)}">${esc(r.full_name)}</a></b>`;
    if r.description != () { out += "\n" + `${esc(r.description)}`; }
    out += "\n\n" + `⭐ ${r.stargazers_count} · 🍴 ${r.forks_count} · isu terbuka ${r.open_issues_count}`;
    if r.language != () { out += "\n" + `Bahasa: ${esc(r.language)}`; }
    if r?.license?.spdx_id != () { out += "\n" + `Lisensi: ${esc(r.license.spdx_id)}`; }
    #{ html: out + "\n" + `Push terakhir: ${r.pushed_at.sub_string(0, 10)}` }
}
