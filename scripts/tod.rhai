//! Main jujur atau tantangan. Pilih sendiri dengan `.tod jujur` atau `.tod tantangan`
fn run(ctx) {
    let truth = [
        "Apa kebohongan kecil terakhir yang kamu ucapkan?", "Siapa orang yang profilnya paling sering kamu intip?",
        "Apa hal paling memalukan yang pernah kamu lakukan di depan umum?", "Apa kebiasaan anehmu saat sedang sendirian?",
        "Kapan terakhir kali kamu menangis, dan kenapa?", "Apa yang terakhir kamu cari di internet?",
        "Siapa di grup ini yang paling bisa kamu percaya?", "Apa penyesalan terbesarmu tahun lalu?",
        "Pernah pura-pura sibuk supaya tidak perlu membalas chat?", "Apa ketakutanmu yang terdengar konyol?",
    ];
    let dare = [
        "Kirim foto ke-7 di galerimu.", "Tulis pesan berikutnya hanya dengan emoji.",
        "Kirim pesan suara berisi nyanyianmu selama 10 detik.", "Puji tiga orang di grup ini.",
        "Ganti foto profilmu dengan gambar kucing selama satu jam.", "Ceritakan lelucon paling garing yang kamu tahu.",
        "Balas tiga chat berikutnya dengan pantun.", "Ketik satu kalimat dengan mata tertutup, lalu kirim.",
        "Kirim stiker yang paling jarang kamu pakai.", "Sebutkan alfabet dari Z ke A lewat pesan suara.",
    ];
    let is_truth = switch ctx.args.to_lower() {
        "jujur" | "truth" => true,
        "tantangan" | "dare" => false,
        "" => rand(0, 1) == 0,
        _ => throw "pilihannya `.tod`, `.tod jujur`, atau `.tod tantangan`"
    };
    let list = if is_truth { truth } else { dare };
    let title = if is_truth { "🤔 Jujur" } else { "🔥 Tantangan" };
    #{ html: `<b>${title}</b>
${list[rand(0, list.len() - 1)]}` }
}
