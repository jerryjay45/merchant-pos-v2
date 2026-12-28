//! Reads the old system's stock `.DBF`, with the field rules of Python's `dbf_import_tab.py`.

#[derive(Debug, Clone, PartialEq, Default)]
pub struct DbfRow {
    pub name: String,
    pub barcode: String,
    /// Before GCT (`PRICE`), and the shelf price the old system showed (`PRICEG`).
    pub price_cents: i64,
    pub shelf_cents: i64,
    pub cost_cents: i64,
    pub gct: bool,
    pub group: String,
    pub quantity: f64,
    /// (quantity, percent off)
    pub tiers: [Option<(f64, f64)>; 2],
}

/// The file's text is Windows-1252; only 0x80–0x9F differ from Latin-1.
fn text(b: &[u8]) -> String {
    const HIGH: &str = "€\u{81}‚ƒ„…†‡ˆ‰Š‹Œ\u{8d}Ž\u{8f}\u{90}‘’“”•–—˜™š›œ\u{9d}žŸ";
    b.iter()
        .map(|&c| if (0x80..0xA0).contains(&c) { HIGH.chars().nth(usize::from(c - 0x80)).unwrap_or('?') } else { c as char })
        .collect::<String>()
        .trim_matches(|c: char| c.is_whitespace() || c == '\0')
        .to_string()
}

/// Every record not marked deleted.
pub fn read(data: &[u8]) -> Result<Vec<DbfRow>, String> {
    let bad = || "That is not a stock DBF file.".to_string();
    if data.len() < 33 {
        return Err(bad());
    }
    let count = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let header = usize::from(u16::from_le_bytes([data[8], data[9]]));
    let size = usize::from(u16::from_le_bytes([data[10], data[11]]));
    let mut fields = Vec::new();
    let (mut at, mut offset) = (32, 1);
    while at + 32 <= data.len() && data[at] != 0x0D {
        let name: String = data[at..at + 11].iter().take_while(|&&c| c != 0).map(|&c| (c as char).to_ascii_uppercase()).collect();
        let len = usize::from(data[at + 16]);
        fields.push((name, offset, len));
        offset += len;
        at += 32;
    }
    let has = |n: &str| fields.iter().any(|f| f.0 == n);
    if size == 0 || offset > size || !has("DESCRIP") || !has("CODE") {
        return Err(bad());
    }
    let body = data.get(header..).ok_or_else(bad)?;
    if body.len() / size < count {
        return Err("The file is cut short. Copy it again with the old program closed.".into());
    }
    let mut rows = Vec::new();
    for record in body.chunks_exact(size).take(count) {
        if record[0] == b'*' {
            continue;
        }
        let get = |n: &str| fields.iter().find(|f| f.0 == n).map(|f| text(&record[f.1..f.1 + f.2])).unwrap_or_default();
        let num = |n: &str| get(n).parse::<f64>().ok().filter(|v| v.is_finite()).unwrap_or(0.0);
        let cents = |v: f64| (v.max(0.0) * 100.0).round() as i64;
        let price = if num("PRICE") != 0.0 { num("PRICE") } else { num("PRICEG") };
        let tier = |n: u8| {
            let qty = num(&format!("QUAN{n}")).round();
            let mut pct = num(&format!("PERCENT{n}"));
            let fixed = num(&format!("PRICEM{n}"));
            if pct <= 0.0 && fixed > 0.0 && fixed < price {
                pct = (1.0 - fixed / price) * 100.0;
            }
            let pct = (pct * 10.0).round() / 10.0;
            (qty > 0.0 && pct > 0.0 && pct <= 100.0).then_some((qty, pct))
        };
        let group = if get("GROUP").is_empty() { get("CATEGORY") } else { get("GROUP") };
        rows.push(DbfRow {
            name: get("DESCRIP"),
            barcode: get("CODE"),
            price_cents: cents(price),
            shelf_cents: cents(num("PRICEG")),
            cost_cents: cents(num("COST")),
            gct: matches!(get("GCT").as_str(), "T" | "t" | "Y" | "y"),
            group: group.to_uppercase(),
            quantity: num("QUANTITY"),
            tiers: [tier(1), tier(2)],
        });
    }
    Ok(rows)
}
