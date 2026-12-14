use confluo_engine::lookalike::check_host;

/// Honest names in many languages and alphabets, as people really write them (accents, other
/// alphabets, no relation to a well-known name). None may be spoken about.
const HONEST: &str = "
münchen.de bücher.de straße.de größe.de köln.de düsseldorf.de zürich.ch genève.ch français.fr café.fr château.fr
élysée.fr noël.fr ça.fr été.fr hôtel.fr forêt.fr españa.es niño.es año.es mañana.es pingüino.es canción.es
sao-paulo.br são-paulo.br coração.pt ação.pt informação.pt città.it università.it perché.it già.it
łódź.pl żółć.pl gdańsk.pl kraków.pl wrocław.pl świat.pl český.cz řeka.cz škola.cz čaj.cz žižkov.cz
slovenčina.sk košice.sk ľudia.sk magyarország.hu győr.hu pécs.hu szőlő.hu íj.hu hírek.hu
türkiye.tr istanbul.tr çiçek.tr şehir.tr ağaç.tr güneş.tr öğrenci.tr ışık.tr
việt-nam.vn hà-nội.vn tiếng-việt.vn đà-nẵng.vn phở.vn người.vn sài-gòn.vn huế.vn
suomi.fi päivä.fi yö.fi åland.ax sverige.se göteborg.se malmö.se ärlig.se norge.no ålesund.no
københavn.dk smørrebrød.dk æble.dk ísland.is þjóð.is reykjavík.is eesti.ee õun.ee tallinn.ee
latvija.lv rīga.lv ūdens.lv lietuva.lt vilnius.lt ąžuolas.lt românia.ro țară.ro școală.ro
българия.bg софия.bg училище.bg россия.рф москва.рф яндекс.рф пример.рф почта.рф книги.рф
украина.укр київ.укр школа.укр србија.срб београд.срб македонија.мкд
ελλάδα.gr αθήνα.gr θάλασσα.gr καλημέρα.gr βιβλίο.gr ελληνικά.ελ
日本.jp 東京.jp 日本語.jp 京都.jp 例え.jp テスト.jp ひらがな.jp 中国.cn 中文.cn 北京.cn 上海.cn 你好.cn 学校.cn
臺灣.tw 台北.tw 香港.hk 한국.kr 서울.kr 한글.kr 학교.kr 대한민국.kr
ไทย.th กรุงเทพ.th โรงเรียน.th ภาษาไทย.th भारत.in दिल्ली.in हिन्दी.in पुस्तक.in
বাংলা.bd ঢাকা.bd தமிழ்.lk சென்னை.in മലയാളം.in తెలుగు.in ગુજરાત.in
السعودية.sa مصر.eg موقع.عرب كتاب.eg مدرسة.sa ایران.ir تهران.ir کتاب.ir پارسی.ir
ישראל.il עברית.il ספר.il תל-אביב.il հայաստան.հայ երևան.հայ գիրք.հայ
საქართველო.გე თბილისი.გე ქართული.გე қазақстан.қаз алматы.қаз
монгол.мон улаанбаатар.мон ኢትዮጵያ.et አዲስ-አበባ.et ខ្មែរ.kh ភ្នំពេញ.kh
ລາວ.la မြန်မာ.mm ශ්‍රී.lk नेपाल.np काठमाडौं.np
beyoğlu.com şişli.com kadıköy.org ankara-üniversitesi.edu.tr
müller-bäckerei.de schön-und-gut.de grüne-wiese.de fußball-verein.de weißbier.de
crème-brûlée.fr boulangerie-à-paris.fr théâtre-français.fr
la-niña.es el-señor.es piñata.mx cañón.mx
mjölk.se smörgås.se bokhandel-å.no
éducation.gouv.fr ville-de-genève.ch universität-wien.at
poczta-łódź.pl zakłady-żywieniowe.pl
kafé-ø.dk kärnten.at österreich.at
наука.рф погода.рф банк-россии.рф новости.рф
";

#[test]
fn honest_names_in_any_alphabet_pass_in_silence() {
    let names: Vec<&str> = HONEST.split_whitespace().collect();
    assert!(names.len() >= 200, "{} names", names.len());
    for n in &names {
        assert_eq!(check_host(n), None, "{n}");
        let wire = idna::domain_to_ascii(n).unwrap_or_default();
        assert_eq!(check_host(&wire), None, "{n} as {wire}");
    }
}

#[test]
fn plain_ascii_names_are_never_spoken_about() {
    for n in [
        "paypa1.com",
        "gooogle.com",
        "micr0soft.com",
        "github.com",
        "paypal.com",
        "127.0.0.1",
        "[::1]",
        "localhost",
        "g00gle.com",
    ] {
        assert_eq!(check_host(n), None, "{n}");
    }
}

#[test]
fn a_mix_that_imitates_a_well_known_name_is_spoken_about() {
    for (name, real) in [
        ("p\u{0430}ypal.com", "paypal"),
        ("g\u{043e}\u{043e}gle.com", "google"),
        ("\u{0430}pple.com", "apple"),
        ("micr\u{043e}soft.com", "microsoft"),
        ("\u{0261}ithub.com", "github"),
        ("faceb\u{043e}\u{043e}k.com", "facebook"),
        ("\u{0430}\u{0440}\u{0440}\u{04cf}\u{0435}.com", "apple"),
        ("paypa\u{04cf}.com", "paypal"),
        ("netfl\u{0456}x.com", "netflix"),
        ("amaz\u{043e}n.com", "amazon"),
        ("l\u{03b9}nkedin.com", "linkedin"),
        ("secure.p\u{0430}ypal.com", "paypal"),
        ("pay\u{0440}al.com", "paypal"),
        ("gıthub.com", "github"),
        ("yаhoo.com", "yahoo"),
        ("diѕcord.com", "discord"),
    ] {
        let got = check_host(name).unwrap_or_else(|| panic!("{name} not found"));
        assert_eq!(got.imitates, real, "{name}");
        let wire = idna::domain_to_ascii(name).unwrap();
        assert_eq!(check_host(&wire).map(|l| l.imitates), Some(real), "{wire}");
    }
}

#[test]
fn a_mixed_name_one_letter_away_is_spoken_about_but_a_plain_distance_is_not() {
    assert!(check_host("p\u{0430}ypals.com").is_some());
    assert_eq!(check_host("paypals.com"), None);
    assert_eq!(check_host("güney.com"), None);
}

#[test]
fn the_sentence_spells_the_address_out_so_it_can_be_told_apart() {
    // Written in the other alphabet the address looks the same as the name it imitates, so the
    // sentence also gives its plain form.
    let found = check_host("p\u{0430}ypal.com").unwrap();
    let said = found.sentence();
    assert!(said.contains("spelled out it is xn--"), "{said}");
    assert_eq!(found.plain, idna::domain_to_ascii("p\u{0430}ypal.com").unwrap());
}
