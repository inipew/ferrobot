//! Lihat jadwal salat hari ini, misalnya `.azan bandung`. Kota terakhir diingat
//! internet: api.aladhan.com
fn run(ctx) {
    let city = if ctx.args != "" { ctx.args } else { store_get("azan_kota") ?? "" };
    if city == "" { throw "kotanya belum ditulis. Contoh: `.azan bandung`"; }
    // Method 20 is the one of the Indonesian ministry.
    let r = http_json(`https://api.aladhan.com/v1/timingsByCity/${date("%d-%m-%Y")}`,
        #{ city: city, country: "Indonesia", method: 20 }, 400);
    let t = if type_of(r.data) == "map" { r.data.timings };
    if t == () { throw `jadwal untuk "${city}" tidak ditemukan. Coba nama kota atau kabupaten terdekat`; }
    store_set("azan_kota", city);
    let name = "";
    for w in city.split() {
        if name != "" { name += " "; }
        name += w.sub_string(0, 1).to_upper() + w.sub_string(1);
    }
    let out = `<b>🕌 Jadwal salat ${esc(name)}</b>
${date("%d-%m-%Y")}
`;
    for x in [["Imsak", "Imsak"], ["Subuh", "Fajr"], ["Terbit", "Sunrise"], ["Zuhur", "Dhuhr"],
        ["Asar", "Asr"], ["Magrib", "Maghrib"], ["Isya", "Isha"]] {
        // Some answers add the zone: "04:12 (WIB)".
        let time = (t[x[1]] ?? "-").split(" ")[0];
        out += "\n" + `${x[0]}: <code>${esc(time)}</code>`;
    }
    #{ html: out + "\n\n<i>Perkiraan dari aladhan.com, bisa berbeda beberapa menit dari jadwal resmi.</i>" }
}
