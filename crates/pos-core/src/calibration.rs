//! Printer calibration: the test sheets and what the answers mean. A raw printer cannot report its
//! paper width or how far the head sits from the tear bar, so it prints a sheet and the person says
//! what they can read. A port of Python's `utils/calibration_sheet.py`.

use crate::escpos::{Line, LineKind};

/// Longer than any receipt printer's line, so it wraps.
pub const RULER_COLUMNS: u32 = 64;
pub const FEED_TEST_LINES: u32 = 16;

fn normal(text: impl Into<String>) -> Line {
    Line::new(text, LineKind::Normal)
}

pub fn ruler_lines() -> Vec<Line> {
    let digit = |n: u32| char::from_digit(n % 10, 10).unwrap_or('0');
    let tens: String = (1..=RULER_COLUMNS).map(|i| if i % 10 == 0 { digit(i / 10) } else { ' ' }).collect();
    let ones: String = (1..=RULER_COLUMNS).map(digit).collect();
    let mut lines = vec![Line::new("WIDTH TEST", LineKind::Title), normal("Read the last number you can"), normal("see on the FIRST ruler line.")];
    for _ in 0..2 {
        lines.push(normal(tens.as_str()));
        lines.push(normal(ones.as_str()));
    }
    lines
}

pub fn feed_test_lines() -> Vec<Line> {
    let n = FEED_TEST_LINES;
    let mut lines = vec![
        Line::new("FEED TEST", LineKind::Title),
        normal("When printing stops, tear the"),
        normal("paper off. Find the last full"),
        normal("numbered line on the torn-off"),
        normal(format!("piece (01 to {n:02}).")),
        Line::new("-".repeat(28), LineKind::Div),
    ];
    lines.extend((1..=n).map(|i| normal(format!("LINE {i:02} {}", ".".repeat(15)))));
    lines
}

pub fn style_test_lines() -> Vec<Line> {
    vec![
        Line::new("STYLE TEST", LineKind::Title),
        Line::new("MY STORE", LineKind::BizName),
        normal("normal text  $1,234.56"),
        Line::new("TOTAL:        $1,234.56", LineKind::Total),
        normal("symbols: - x ' \" ... <= e n"),
        normal("From: \u{2014} \u{d7} \u{2019} \u{2026} \u{2264} \u{e9} \u{f1}"),
        normal("(line above: raw characters)"),
    ]
}

/// Blank lines needed so the last printed line clears the tear bar: the lines after the last one
/// seen were still inside the printer, plus one of margin.
pub fn suggest_feed(last_visible_line: u32) -> u32 {
    FEED_TEST_LINES - last_visible_line.min(FEED_TEST_LINES) + 1
}

/// What the answers change: (columns, feed lines). `columns` is None when the person left the box
/// as it was; `last_line` blank means the feed test was not answered.
pub fn results(columns: Option<&str>, last_line: &str) -> Result<(Option<u32>, Option<u32>), String> {
    let number = |text: &str, lo: u32, hi: u32, what: &str| {
        text.trim().parse::<u32>().ok().filter(|n| (lo..=hi).contains(n)).ok_or_else(|| format!("{what}: enter a number from {lo} to {hi}."))
    };
    let columns = columns.map(|c| number(c, 16, 80, "Last column number")).transpose()?;
    let feed = match last_line.trim() {
        "" => None,
        t => Some(suggest_feed(number(t, 1, FEED_TEST_LINES, "Last full line")?)),
    };
    Ok((columns, feed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    /// Expected values come from hashing Python's sheets the same way.
    #[test]
    fn the_sheets_are_pythons() {
        let hash = |lines: Vec<Line>| {
            let text = lines.iter().map(|l| format!("{}|{}", l.kind.name(), l.text)).collect::<Vec<_>>().join("\n");
            Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect::<String>()
        };
        assert_eq!(hash(ruler_lines()), "cf5e7395ccd46482e83c9b946ea86fa336bf02034b7ea67c2ed1d2bce1ecd558");
        assert_eq!(hash(feed_test_lines()), "0cbc815102e69ed752f6ce1df18f8ba7fc87c815a7ec350e084837a3e4ecea10");
        assert_eq!(hash(style_test_lines()), "b7f9c235a03a0d3cedc7dc1937c885a27e8aa27c8c433d4b351f3f0b5f94be1d");
    }

    #[test]
    fn answers_become_columns_and_feed() {
        assert_eq!((suggest_feed(16), suggest_feed(10), suggest_feed(99)), (1, 7, 1));
        assert_eq!(results(None, ""), Ok((None, None)));
        assert_eq!(results(Some(" 42 "), "12"), Ok((Some(42), Some(5))));
        assert!(results(Some("8"), "").is_err() && results(None, "0").is_err() && results(None, "17").is_err());
    }
}
