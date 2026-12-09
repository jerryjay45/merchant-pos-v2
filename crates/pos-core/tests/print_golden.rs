//! Every value here was produced by running the Python app's printing helpers
//! (`tests/golden/gen_print_golden.py`). The Rust port must give exactly the same answers, so a
//! printer that worked with the Python app gets the same bytes and the same layout.

use std::collections::BTreeMap;

use pos_core::{
    escpos::{build_escpos_bytes, drawer_kick_bytes, Line, LineKind},
    print_layout::{columns_from_settings, finalize_lines, fold_text, layout_from_values, setup_code, validate_value, FinishOverrides, FoldTarget, Layout, Values},
    printer_check::{check_queue, columns_for_width_mm, columns_for_width_mm_str, PrintQueue},
    printer_profiles::{matching_profile, PROFILES},
};
use serde_json::Value;

fn golden() -> Value {
    serde_json::from_str(include_str!("golden/print_golden.json")).expect("golden file")
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap()
}

fn values_of(v: &Value) -> Values {
    v.as_object().unwrap().iter().map(|(k, v)| (k.clone(), s(v).to_string())).collect()
}

fn lines_of(v: &Value) -> Vec<Line> {
    v.as_array().unwrap().iter().map(|l| Line::new(s(&l[0]), LineKind::from_name(s(&l[1])))).collect()
}

#[test]
fn settings_are_checked_with_the_same_verdict_and_words() {
    let g = golden();
    for c in g["validate"].as_array().unwrap() {
        let (key, value) = (s(&c[0]), s(&c[1]));
        let want = &c[2];
        let got = validate_value(key, value);
        if want[0].as_bool().unwrap() {
            assert_eq!(got, Ok(s(&want[1]).to_string()), "{key} = {value:?}");
        } else {
            assert_eq!(got, Err(s(&want[2]).to_string()), "{key} = {value:?}");
        }
    }
}

#[test]
fn paper_widths_give_the_same_columns() {
    let g = golden();
    for c in g["columns_for_width"].as_array().unwrap() {
        let got = match &c[0] {
            Value::Number(n) => columns_for_width_mm(n.as_f64().unwrap()),
            Value::String(t) => columns_for_width_mm_str(t),
            _ => 40, // Python's None: not a number, so the fallback
        };
        assert_eq!(u64::from(got), c[1].as_u64().unwrap(), "width {:?}", c[0]);
    }
    for c in g["columns_from_settings"].as_array().unwrap() {
        assert_eq!(u64::from(columns_from_settings(s(&c[0]), s(&c[1]), s(&c[2]))), c[3].as_u64().unwrap(), "{c:?}");
    }
}

#[test]
fn layouts_built_from_settings_match_field_for_field() {
    let g = golden();
    for c in g["layouts"].as_array().unwrap() {
        let l = layout_from_values(&values_of(&c[0]));
        let w = &c[1];
        let ctx = format!("{:?}", c[0]);
        assert_eq!(u64::from(l.columns), w["columns"].as_u64().unwrap(), "columns {ctx}");
        assert_eq!(u64::from(l.margin), w["margin"].as_u64().unwrap(), "margin {ctx}");
        assert_eq!(l.feed_lines.map(u64::from), w["feed_lines"].as_u64(), "feed {ctx}");
        assert_eq!(l.form_feed, w["form_feed"].as_bool().unwrap(), "form_feed {ctx}");
        assert_eq!(l.divider, s(&w["divider"]), "divider {ctx}");
        assert_eq!(l.escpos, w["escpos"].as_bool().unwrap(), "escpos {ctx}");
        assert_eq!(l.font, s(&w["font"]), "font {ctx}");
        assert_eq!(l.heading_size, s(&w["heading_size"]), "heading {ctx}");
        assert_eq!(l.total_size, s(&w["total_size"]), "total {ctx}");
        assert_eq!(l.raster_pt.map(u64::from), w["raster_pt"].as_u64(), "raster {ctx}");
        for (got, key) in [(l.show_address, "show_address"), (l.show_phone, "show_phone"), (l.show_trn, "show_trn"), (l.show_cashier, "show_cashier")] {
            assert_eq!(got, w[key].as_bool().unwrap(), "{key} {ctx}");
        }
        let strs = |v: &Value| v.as_array().unwrap().iter().map(|x| s(x).to_string()).collect::<Vec<_>>();
        assert_eq!(l.header_extra, strs(&w["header_extra"]), "header_extra {ctx}");
        assert_eq!(l.footer_extra, strs(&w["footer_extra"]), "footer_extra {ctx}");
        assert_eq!(u64::from(l.width()), w["width"].as_u64().unwrap(), "width {ctx}");
    }
}

#[test]
fn characters_the_printer_cannot_print_fold_the_same_way() {
    let g = golden();
    for c in g["fold"].as_array().unwrap() {
        let target = match &c[1] {
            Value::String(t) if t == "ascii" => Some(FoldTarget::Ascii),
            Value::String(_) => Some(FoldTarget::Cp437),
            _ => None,
        };
        assert_eq!(fold_text(s(&c[0]), target), s(&c[2]), "{:?} for {:?}", c[0], c[1]);
    }
}

#[test]
fn the_finish_pass_gives_the_same_lines() {
    let g = golden();
    for c in g["finalize"].as_array().unwrap() {
        let kw = &c["layout"];
        let layout = Layout {
            feed_lines: kw["feed_lines"].as_u64().map(|n| n as u32),
            margin: kw["margin"].as_u64().unwrap() as u32,
            divider: s(&kw["divider"]).to_string(),
            ..Layout::default()
        };
        let over = FinishOverrides {
            feed: c["feed_override"].as_array().map(|a| a[1].as_i64()),
            margin: c["margin_override"].as_array().map(|a| a[1].as_i64()),
        };
        let fold = match &c["fold"] {
            Value::String(t) if t == "ascii" => Some(FoldTarget::Ascii),
            Value::String(_) => Some(FoldTarget::Cp437),
            _ => None,
        };
        let got = finalize_lines(&lines_of(&c["lines"]), &layout, over, fold);
        let want = lines_of(&c["out"]);
        assert_eq!(got, want, "layout {kw:?} feed {:?} margin {:?} fold {:?}", c["feed_override"], c["margin_override"], c["fold"]);
    }
}

#[test]
fn escpos_bytes_are_identical_to_what_python_escpos_produced() {
    let g = golden();
    let cases = g["escpos"].as_array().unwrap();
    assert_eq!(cases.len(), 144);
    for c in cases {
        let got = build_escpos_bytes(&lines_of(&c["lines"]), c["cut"].as_bool().unwrap(), s(&c["font"]), s(&c["heading"]), s(&c["total"]));
        let hex: String = got.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, s(&c["hex"]), "lines {:?} cut {} font {} heading {} total {}", c["lines"], c["cut"], c["font"], c["heading"], c["total"]);
    }
    for c in g["kick"].as_array().unwrap() {
        let hex: String = drawer_kick_bytes(c[0].as_u64().unwrap() as u8).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hex, s(&c[1]), "pin {}", c[0]);
    }
}

#[test]
fn setup_codes_match() {
    let g = golden();
    for c in g["setup_code"].as_array().unwrap() {
        assert_eq!(setup_code(&values_of(&c[0])), s(&c[1]), "{:?}", c[0]);
    }
}

#[test]
fn profiles_and_their_matching_are_the_same() {
    let g = golden();
    let ps = g["profiles"].as_array().unwrap();
    assert_eq!(ps.len(), PROFILES.len());
    for (p, c) in PROFILES.iter().zip(ps) {
        assert_eq!((p.id, p.name, p.description), (s(&c[0]), s(&c[1]), s(&c[2])));
        let vals = c[3].as_object().unwrap();
        assert_eq!(vals.len(), p.values.len());
        for (k, v) in p.values {
            assert_eq!(s(&vals[k]), v, "{} {k}", p.id);
        }
    }
    for c in g["matching_profile"].as_array().unwrap() {
        assert_eq!(matching_profile(&values_of(&c[0])), c[1].as_str(), "{:?}", c[0]);
    }
}

#[test]
fn the_queue_check_says_the_same_things() {
    let g = golden();
    for c in g["check_queue"].as_array().unwrap() {
        let queues: Vec<PrintQueue> = c[2]
            .as_array()
            .unwrap()
            .iter()
            .map(|q| PrintQueue { name: s(&q["name"]).into(), driver: s(&q["driver"]).into(), port: s(&q["port"]).into() })
            .collect();
        let got: Vec<(String, String)> = check_queue(s(&c[0]), s(&c[1]), &queues).into_iter().map(|(sev, t)| (sev.name().to_string(), t)).collect();
        let want: Vec<(String, String)> = c[3].as_array().unwrap().iter().map(|n| (s(&n[0]).to_string(), s(&n[1]).to_string())).collect();
        assert_eq!(got, want, "{:?} {:?}", c[0], c[1]);
    }
    // keep the unused-map import honest
    let _: BTreeMap<String, String> = BTreeMap::new();
}
