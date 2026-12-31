//! Daftar tugas: .todo | .todo <teks> | .todo done <nomor>
fn run(ctx) {
    let items = store_get("todo");
    if items == () { items = []; }

    if ctx.args.starts_with("done ") {
        let n = parse_int(ctx.args.sub_string(5));
        if n < 1 || n > items.len() { return `Nomor ${n} tidak ada`; }
        items.remove(n - 1);
        store_set("todo", items);
    } else if ctx.args != "" {
        items.push(ctx.args);
        store_set("todo", items);
    }

    if items.is_empty() { return "✨ Tidak ada tugas"; }
    let out = "<b>📝 Tugas</b>";
    let i = 1;
    for item in items {
        out += "\n" + `${i}. ${esc(item)}`;
        i += 1;
    }
    #{ html: out }
}
