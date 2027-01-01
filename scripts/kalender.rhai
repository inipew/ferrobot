//! Tampilkan kalender bulan ini, atau bulan lain, misalnya `.kalender 2 2027`
fn run(ctx) {
    let month = parse_int(date("%m"));
    let year = parse_int(date("%Y"));
    let today = parse_int(date("%d"));
    let names = ["Januari", "Februari", "Maret", "April", "Mei", "Juni", "Juli", "Agustus",
        "September", "Oktober", "November", "Desember"];
    let now = [month, year];
    let args = if ctx.args == "" { [] } else { ctx.args.split() };
    if args.len() > 0 {
        month = number(args[0]) ?? 0;
        // By name, also shortened: "feb".
        let wanted = args[0].to_lower();
        if wanted.len() >= 3 {
            for i in 0..12 { if names[i].to_lower().starts_with(wanted) { month = i + 1; } }
        }
    }
    if args.len() > 1 { year = number(args[1]) ?? 0; }
    if args.len() > 2 || month < 1 || month > 12 || year < 1600 || year > 9999 {
        throw "bulannya tidak dikenali. Contoh: `.kalender 2 2027`, atau `.kalender februari`";
    }
    if [month, year] != now { today = 0; }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][month - 1];
    // Sakamoto's method; Monday first.
    let shift = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4][month - 1];
    let y = if month < 3 { year - 1 } else { year };
    let start = (y + y / 4 - y / 100 + y / 400 + shift + 1 + 6) % 7;
    let out = "Sn Sl Rb Km Jm Sb Mg\n";
    for i in 0..start { out += "   "; }
    for d in 1..days + 1 {
        let s = d.to_string();
        out += if s.len() < 2 { " " + s } else { s };
        out += if (start + d) % 7 == 0 { "\n" } else { " " };
    }
    out.trim();
    let head = `<b>${names[month - 1]} ${year}</b>`;
    if today > 0 { head += `, hari ini tanggal ${today}`; }
    #{ html: `${head}
<pre>${out}</pre>` }
}
