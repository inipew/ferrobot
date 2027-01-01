//! Catat daftar tugas. Tambahkan dengan `.todo beli kopi`, dan coret yang selesai dengan `.todo done 1`
fn run(ctx) {
    let items = store_get("todo") ?? [];
    let words = ctx.args.split_first();
    let note = "";

    if ["done", "selesai"].contains(words[0].to_lower()) {
        let n = number(words[1]) ?? 0;
        if items.is_empty() { throw "daftar tugasnya masih kosong"; }
        if n < 1 || n > items.len() { throw "tulis nomor tugasnya, dari 1 sampai " + items.len() + ". Contoh: `.todo done 1`"; }
        note = `✅ Selesai: ${esc(items.remove(n - 1))}` + "\n\n";
        store_set("todo", items);
    } else if ctx.args != "" {
        if items.len() >= 100 { throw "daftarnya sudah berisi 100 tugas. Selesaikan dulu sebagian"; }
        items.push(ctx.args);
        store_set("todo", items);
    }

    if items.is_empty() { return #{ html: note + "✨ Tidak ada tugas." }; }
    let out = note + "<b>📝 Daftar tugas</b>";
    let i = 1;
    for item in items {
        out += "\n" + `${i}. ${esc(item)}`;
        i += 1;
    }
    #{ html: out }
}
