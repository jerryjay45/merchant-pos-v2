//! The Python sample / preview lines (`tests/golden/gen_samples_golden.py`) for every kind, a few
//! layouts and business details. The Rust samples must produce the same lines, kind for kind.

use pos_core::{
    print_layout::Layout,
    receipt_samples::{preview_lines, sample_biz, SampleKind},
    setup_settings::BusinessDetails,
};
use serde_json::Value;

fn s(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

#[test]
fn every_sample_comes_out_the_same_as_in_python() {
    let cases: Vec<Value> = serde_json::from_str(include_str!("golden/samples_golden.json")).unwrap();
    assert_eq!(cases.len(), 48);
    for c in &cases {
        let real = BusinessDetails {
            name: s(&c["real"]["name"]),
            subtitle: s(&c["real"]["subtitle"]),
            address: s(&c["real"]["address"]),
            phone: s(&c["real"]["phone"]),
            email: String::new(),
            tax_id: s(&c["real"]["tax_id"]),
            receipt_footer: s(&c["real"]["receipt_footer"]),
        };
        let biz = sample_biz(&real);
        let want = &c["biz"];
        assert_eq!(
            (biz.name.as_str(), biz.address.as_str(), biz.phone.as_str(), biz.tax_id.as_str(), biz.subtitle.as_str(), biz.receipt_footer.as_deref()),
            (s(&want["name"]).as_str(), s(&want["address"]).as_str(), s(&want["phone"]).as_str(), s(&want["tax_id"]).as_str(), s(&want["subtitle"]).as_str(), Some(s(&want["receipt_footer"]).as_str())),
            "sample_biz for {}",
            c["real"]
        );
        let l = &c["layout"];
        let strs = |v: &Value| v.as_array().unwrap().iter().map(s).collect::<Vec<_>>();
        let layout = Layout {
            columns: l["columns"].as_u64().unwrap() as u32,
            margin: l["margin"].as_u64().unwrap() as u32,
            escpos: l["escpos"].as_bool().unwrap(),
            heading_size: s(&l["heading_size"]),
            show_phone: l["show_phone"].as_bool().unwrap(),
            header_extra: strs(&l["header_extra"]),
            footer_extra: strs(&l["footer_extra"]),
            ..Layout::default()
        };
        assert_eq!(u64::from(layout.width()), l["width"].as_u64().unwrap());
        let got: Vec<(String, String)> = preview_lines(SampleKind::from_name(&s(&c["kind"])), &biz, &s(&c["currency"]), &layout, "08/12/2026 17:05", 16.5)
            .into_iter()
            .map(|x| (x.text, x.kind.name().to_string()))
            .collect();
        let want_lines: Vec<(String, String)> = c["out"].as_array().unwrap().iter().map(|x| (s(&x[0]), s(&x[1]))).collect();
        if got != want_lines {
            let first = got.iter().zip(&want_lines).position(|(a, b)| a != b).unwrap_or(got.len().min(want_lines.len()));
            panic!("{} differs at line {first}: rust {:?} / python {:?} ({} vs {} lines)", s(&c["kind"]), got.get(first), want_lines.get(first), got.len(), want_lines.len());
        }
    }
}
