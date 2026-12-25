//! Indonesian national holidays and collective leave, SKB 3 Menteri.
//! https://setneg.go.id/baca/index/inilah_skb_3_menteri_libur_nasional_dan_cuti_bersama_2026
//! https://setneg.go.id/baca/index/inilah_skb_3_menteri_libur_nasional_dan_cuti_bersama_2027

// (month, day, collective leave, display name)
type Holiday = (u32, usize, bool, &'static str);
const DAYS_2026: &[Holiday] = &[
    (1, 1, false, "Tahun Baru"),
    (1, 16, false, "Isra Mikraj"),
    (2, 16, true, "Imlek"),
    (2, 17, false, "Imlek"),
    (3, 18, true, "Nyepi"),
    (3, 19, false, "Nyepi"),
    (3, 20, true, "Idulfitri"),
    (3, 21, false, "Idulfitri"),
    (3, 22, false, "Idulfitri"),
    (3, 23, true, "Idulfitri"),
    (3, 24, true, "Idulfitri"),
    (4, 3, false, "Wafat Yesus Kristus"),
    (4, 5, false, "Paskah"),
    (5, 1, false, "Hari Buruh"),
    (5, 14, false, "Kenaikan Yesus Kristus"),
    (5, 15, true, "Kenaikan Yesus Kristus"),
    (5, 27, false, "Iduladha"),
    (5, 28, true, "Iduladha"),
    (5, 31, false, "Waisak"),
    (6, 1, false, "Hari Lahir Pancasila"),
    (6, 16, false, "Tahun Baru Islam"),
    (8, 17, false, "Hari Kemerdekaan"),
    (8, 25, false, "Maulid Nabi"),
    (12, 24, true, "Natal"),
    (12, 25, false, "Natal"),
];
const DAYS_2027: &[Holiday] = &[
    (1, 1, false, "Tahun Baru"),
    (1, 5, false, "Isra Mikraj"),
    (2, 5, true, "Imlek"),
    (2, 6, false, "Imlek"),
    (3, 8, false, "Nyepi"),
    (3, 9, true, "Idulfitri"),
    (3, 10, false, "Idulfitri"),
    (3, 11, false, "Idulfitri"),
    (3, 12, true, "Idulfitri"),
    (3, 15, true, "Idulfitri"),
    (3, 25, true, "Wafat Yesus Kristus"),
    (3, 26, false, "Wafat Yesus Kristus"),
    (3, 28, false, "Paskah"),
    (5, 1, false, "Hari Buruh"),
    (5, 6, false, "Kenaikan Yesus Kristus"),
    (5, 17, false, "Iduladha"),
    (5, 18, true, "Iduladha"),
    (5, 19, true, "Waisak"),
    (5, 20, false, "Waisak"),
    (6, 1, false, "Hari Lahir Pancasila"),
    (6, 6, false, "Tahun Baru Islam"),
    (8, 15, false, "Maulid Nabi"),
    (8, 17, false, "Hari Kemerdekaan"),
    (12, 24, true, "Natal"),
    (12, 25, false, "Natal"),
    (12, 26, false, "Isra Mikraj"),
];

// Indexed by day of month, with 0 reserved for blank calendar cells.
pub(super) fn calendar(year: i32, month: u32) -> (Vec<i32>, String) {
    let mut markers = vec![0; 32];
    let days = match year {
        2026 => DAYS_2026,
        2027 => DAYS_2027,
        _ => return (markers, format!("Data libur {year} belum tersedia")),
    };
    let mut lines = Vec::new();
    for &(m, day, leave, name) in days {
        if m == month {
            markers[day] = if leave { 2 } else { 1 };
            let kind = if leave { "Cuti bersama" } else { "Libur" };
            lines.push(format!("{day:02}  {kind} · {name}"));
        }
    }
    if lines.is_empty() {
        lines.push("Tidak ada libur nasional atau cuti bersama".to_owned());
    }
    (markers, lines.join("\n"))
}

#[test]
fn official_totals_and_year_boundaries() {
    for (year, total) in [(2026, 17), (2027, 18)] {
        let markers: Vec<_> = (1..=12).flat_map(|month| calendar(year, month).0).collect();
        assert_eq!(markers.iter().filter(|&&v| v == 1).count(), total);
        assert_eq!(markers.iter().filter(|&&v| v == 2).count(), 8);
    }
    assert_eq!(calendar(2026, 12).0[24], 2);
    assert_eq!(calendar(2027, 1).0[5], 1);
    assert_ne!(calendar(2027, 7).1, calendar(2028, 7).1);
}
