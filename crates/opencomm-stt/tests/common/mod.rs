//! Word error rate for bilingual comms. Spelling variants that are not recognition errors count as equal.

fn fold(c: char) -> char {
    match c {
        'á' | 'à' | 'ä' | 'â' => 'a',
        'é' | 'è' | 'ë' | 'ê' => 'e',
        'í' | 'ï' | 'ì' | 'î' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' => 'o',
        'ú' | 'ü' | 'ù' | 'û' => 'u',
        'ñ' => 'n',
        c => c,
    }
}

/// Lowercase, no accents, no punctuation, split on anything not alphanumeric.
pub fn norm_words(s: &str) -> Vec<String> {
    let s: String = s
        .to_lowercase()
        .chars()
        .filter(|c| !matches!(c, '\'' | '’' | '\u{301}' | '\u{303}'))
        .map(fold)
        .collect();
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_owned)
        .collect()
}

/// 0..=999 in words, accents already folded.
pub fn number_words(n: u32, es: bool) -> String {
    const EN: [&str; 20] = [
        "zero",
        "one",
        "two",
        "three",
        "four",
        "five",
        "six",
        "seven",
        "eight",
        "nine",
        "ten",
        "eleven",
        "twelve",
        "thirteen",
        "fourteen",
        "fifteen",
        "sixteen",
        "seventeen",
        "eighteen",
        "nineteen",
    ];
    const EN10: [&str; 10] = [
        "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
    ];
    const ES: [&str; 30] = [
        "cero",
        "uno",
        "dos",
        "tres",
        "cuatro",
        "cinco",
        "seis",
        "siete",
        "ocho",
        "nueve",
        "diez",
        "once",
        "doce",
        "trece",
        "catorce",
        "quince",
        "dieciseis",
        "diecisiete",
        "dieciocho",
        "diecinueve",
        "veinte",
        "veintiuno",
        "veintidos",
        "veintitres",
        "veinticuatro",
        "veinticinco",
        "veintiseis",
        "veintisiete",
        "veintiocho",
        "veintinueve",
    ];
    const ES10: [&str; 10] = [
        "",
        "",
        "veinte",
        "treinta",
        "cuarenta",
        "cincuenta",
        "sesenta",
        "setenta",
        "ochenta",
        "noventa",
    ];
    const ES100: [&str; 10] = [
        "",
        "ciento",
        "doscientos",
        "trescientos",
        "cuatrocientos",
        "quinientos",
        "seiscientos",
        "setecientos",
        "ochocientos",
        "novecientos",
    ];
    match (es, n) {
        (_, 1000..) => n.to_string(),
        (false, 0..20) => EN[n as usize].into(),
        (false, 20..100) => format!(
            "{} {}",
            EN10[n as usize / 10],
            if n.is_multiple_of(10) {
                ""
            } else {
                EN[n as usize % 10]
            }
        )
        .trim()
        .into(),
        (false, _) => format!(
            "{} hundred {}",
            EN[n as usize / 100],
            if n.is_multiple_of(100) {
                String::new()
            } else {
                number_words(n % 100, false)
            }
        )
        .trim()
        .into(),
        (true, 0..30) => ES[n as usize].into(),
        (true, 30..100) => {
            if n.is_multiple_of(10) {
                ES10[n as usize / 10].into()
            } else {
                format!("{} y {}", ES10[n as usize / 10], ES[n as usize % 10])
            }
        }
        (true, 100) => "cien".into(),
        (true, _) => format!(
            "{} {}",
            ES100[n as usize / 100],
            if n.is_multiple_of(100) {
                String::new()
            } else {
                number_words(n % 100, true)
            }
        )
        .trim()
        .into(),
    }
}

/// Folds spelling variants that are not recognition errors.
/// `es`: language used to spell out digits (use the language of the reference).
pub fn canon(s: &str, es: bool) -> Vec<String> {
    let mut w = norm_words(s);
    // "q42" -> cue 42, "in" "ears" stays two words
    w = w
        .into_iter()
        .flat_map(|x| {
            if let Some(d) = x
                .strip_prefix('q')
                .filter(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
            {
                vec!["cue".into(), d.to_owned()]
            } else if let Some(d) = x
                .strip_prefix("lxq")
                .filter(|d| !d.is_empty() && d.chars().all(|c| c.is_ascii_digit()))
            {
                vec!["lx".into(), "cue".into(), d.to_owned()]
            } else if x == "khz" {
                vec!["kilohertz".into()]
            } else if x == "inears" {
                vec!["in".into(), "ears".into()]
            } else {
                vec![x]
            }
        })
        .collect();
    let mut out: Vec<String> = vec![];
    let mut i = 0;
    while i < w.len() {
        let g = |k: usize| w.get(i + k).map(String::as_str).unwrap_or("");
        let (tok, n) = match (g(0), g(1), g(2)) {
            ("q", _, _) => ("cue".to_owned(), 1),
            ("stand", "by", _) => ("standby".to_owned(), 2),
            ("f", "o", "h") => ("foh".to_owned(), 3),
            ("l", "x", _) => ("lx".to_owned(), 2),
            ("r", "f", _) => ("rf".to_owned(), 2),
            ("a", "2" | "two", _) => ("a2".to_owned(), 2),
            ("play", "back", _) => ("playback".to_owned(), 2),
            ("black", "out", _) => ("blackout".to_owned(), 2),
            ("back", "stage", _) => ("backstage".to_owned(), 2),
            ("hand", "held", _) => ("handheld".to_owned(), 2),
            (a, _, _) => (a.to_owned(), 1),
        };
        i += n;
        match tok.parse::<u32>() {
            Ok(v) => out.extend(number_words(v, es).split(' ').map(str::to_owned)),
            Err(_) => out.push(tok),
        }
    }
    out
}

pub fn edits<T: PartialEq>(r: &[T], h: &[T]) -> usize {
    let mut d: Vec<usize> = (0..=h.len()).collect();
    for (i, a) in r.iter().enumerate() {
        let mut p = d[0];
        d[0] = i + 1;
        for (j, b) in h.iter().enumerate() {
            let c = (d[j + 1] + 1).min(d[j] + 1).min(p + (a != b) as usize);
            p = d[j + 1];
            d[j + 1] = c;
        }
    }
    d[h.len()]
}
