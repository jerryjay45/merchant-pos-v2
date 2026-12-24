//! Quantities: whole numbers or decimals (0.5, 3.5), kept to three decimal places. Same rules as
//! the Python `utils/quantity.py`. Stock is stored like this (`ROUND(x, 3)` in SQL) so 0.1 sold
//! three times leaves 0.7, not 0.7000000000000001, and shown as people write it ("3", "0.5").

pub const QTY_DECIMALS: i32 = 3;

/// How a product is sold. Weighed products are priced, costed and stocked per lb or kg.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SoldBy {
    #[default]
    Each,
    Lb,
    Kg,
}

impl SoldBy {
    /// From the `sold_by` column (NULL = each).
    pub fn from_column(value: Option<&str>) -> Self {
        match value {
            Some("lb") => Self::Lb,
            Some("kg") => Self::Kg,
            _ => Self::Each,
        }
    }

    /// "lb" or "kg"; `None` for goods sold by the piece. This is also what the column stores.
    pub fn unit(self) -> Option<&'static str> {
        match self {
            Self::Each => None,
            Self::Lb => Some("lb"),
            Self::Kg => Some("kg"),
        }
    }

    /// The position in the "Sold by" box: Each, lb, kg.
    pub fn index(self) -> i32 {
        self as i32
    }

    pub fn from_index(i: i32) -> Self {
        match i {
            1 => Self::Lb,
            2 => Self::Kg,
            _ => Self::Each,
        }
    }
}

/// Is this a size a case can have: above 0, at most `max`, to three decimals?
pub fn case_size_ok(units: f64, max: u32) -> bool {
    units.is_finite() && clean_qty(units) > 0.0 && units <= f64::from(max)
}

/// Rounds to three decimals (the file's precision). Anything that is not a finite number is 0.
pub fn clean_qty(q: f64) -> f64 {
    if !q.is_finite() {
        return 0.0;
    }
    let r = (q * 1000.0).round() / 1000.0;
    if r == 0.0 { 0.0 } else { r } // never "-0"
}

/// The quantity as people write it: `3`, `0.5`, `3.5`, `0.125`; never `3.0` or `0.30000000000000004`.
pub fn fmt_qty(q: f64) -> String {
    let r = clean_qty(q);
    if r == r.trunc() {
        format!("{}", r as i64)
    } else {
        let s = format!("{r:.3}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// What a person typed (`3.5`, ` .5 `, `3,5`), or None when it is not a number.
pub fn parse_decimal_qty(text: &str) -> Option<f64> {
    let t = text.trim().replace(',', ".");
    if t.is_empty() || t == "." {
        return None;
    }
    t.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Whole cases in `units` of stock (a half case does not count), and the loose units left over.
pub fn cases_and_loose(units: f64, per_case: u32) -> (i64, f64) {
    let per = f64::from(per_case.max(1));
    let u = units.max(0.0);
    let cases = (u / per).floor();
    (cases as i64, clean_qty(u - cases * per))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantities_round_to_three_decimals_and_whole_numbers_stay_whole() {
        assert_eq!(clean_qty(0.1 + 0.2), 0.3);
        assert_eq!(clean_qty(0.7000000000000001), 0.7);
        assert_eq!(clean_qty(1.23456), 1.235);
        assert_eq!(clean_qty(f64::NAN), 0.0);
        assert_eq!(clean_qty(-0.0004), 0.0);
        for (q, shown) in [(3.0, "3"), (0.5, "0.5"), (3.5, "3.5"), (0.125, "0.125"), (0.30000000000000004, "0.3"), (-2.0, "-2"), (-0.5, "-0.5"), (1000.0, "1000")] {
            assert_eq!(fmt_qty(q), shown, "{q}");
        }
    }

    #[test]
    fn typed_quantities_take_a_comma_or_a_point() {
        assert_eq!(parse_decimal_qty("3.5"), Some(3.5));
        assert_eq!(parse_decimal_qty(" .5 "), Some(0.5));
        assert_eq!(parse_decimal_qty("3,5"), Some(3.5));
        for bad in ["", " ", ".", "abc", "1.2.3", "inf", "NaN"] {
            assert_eq!(parse_decimal_qty(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_half_case_does_not_make_a_case() {
        assert_eq!(cases_and_loose(30.0, 12), (2, 6.0));
        assert_eq!(cases_and_loose(11.5, 12), (0, 11.5));
        assert_eq!(cases_and_loose(-4.0, 12), (0, 0.0));
        assert_eq!(cases_and_loose(24.0, 12), (2, 0.0));
    }
}
