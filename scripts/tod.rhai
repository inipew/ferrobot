//! Truth or dare: .tod, .tod jujur, .tod tantangan
fn run(ctx) {
    let truth = [
        "Apa kebohongan kecil terakhir yang kamu ucapkan?", "Siapa orang yang paling sering kamu stalk?",
        "Apa hal paling memalukan yang pernah kamu lakukan di depan umum?", "Apa kebiasaan anehmu saat sendirian?",
        "Kapan terakhir kali kamu menangis, dan kenapa?", "Apa yang kamu cari terakhir di internet?",
        "Siapa di grup ini yang paling bisa kamu percaya?", "Apa penyesalan terbesarmu tahun lalu?",
        "Pernah pura-pura sibuk supaya tidak perlu membalas chat?", "Apa ketakutanmu yang terdengar konyol?",
    ];
    let dare = [
        "Kirim foto ke-7 di galerimu.", "Tulis pesan berikutnya hanya dengan emoji.",
        "Kirim pesan suara menyanyi selama 10 detik.", "Puji tiga orang di grup ini.",
        "Ganti foto profilmu jadi gambar kucing selama satu jam.", "Ceritakan lelucon paling garing yang kamu tahu.",
        "Balas tiga chat berikutnya dengan pantun.", "Ketik kalimat dengan mata tertutup, lalu kirim.",
        "Kirim sticker yang paling jarang kamu pakai.", "Sebutkan alfabet terbalik lewat pesan suara.",
    ];
    let is_truth = switch ctx.args { "jujur" => true, "tantangan" => false, _ => rand(0, 1) == 0 };
    let list = if is_truth { truth } else { dare };
    let title = if is_truth { "🤔 Jujur" } else { "🔥 Tantangan" };
    #{ html: `<b>${title}</b>
${list[rand(0, list.len() - 1)]}` }
}
