//! Jadwal salat hari ini: .azan bandung. Kota terakhir diingat
//! internet: api.aladhan.com
fn run(ctx) {
    let city = if ctx.args != "" { ctx.args } else { store_get("azan_kota") ?? "" };
    if city == "" { throw "tulis kotanya, misalnya: azan bandung"; }
    // Method 20 is the one of the Indonesian ministry.
    let r = http_json(`https://api.aladhan.com/v1/timingsByCity/${date("%d-%m-%Y")}`,
        #{ city: city, country: "Indonesia", method: 20 });
    let t = r?.data?.timings;
    if t == () { throw "jadwal untuk kota itu tidak ditemukan"; }
    store_set("azan_kota", city);
    let out = `<b>🕌 ${esc(city)}</b>, ${date("%d-%m-%Y")}
`;
    for x in [["Imsak", "Imsak"], ["Subuh", "Fajr"], ["Terbit", "Sunrise"], ["Zuhur", "Dhuhr"],
        ["Asar", "Asr"], ["Magrib", "Maghrib"], ["Isya", "Isha"]] {
        // Some answers add the zone: "04:12 (WIB)".
        let time = (t[x[1]] ?? "-").split(" ")[0];
        out += "\n" + `${x[0]}: <code>${esc(time)}</code>`;
    }
    #{ html: out + "\n\n<i>Perkiraan dari aladhan.com, bisa beda beberapa menit dari jadwal resmi.</i>" }
}
