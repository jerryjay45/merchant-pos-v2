//! Python's `textwrap.wrap` and the pickup ticket for tricky product names
//! (`tests/golden/gen_pickup_golden.py`). The Rust port must wrap in exactly the same places.

use pos_core::{
    pickup_ticket::{format_pickup_lines, order_number, PickupItem, PickupReceipt},
    print_layout::Values,
    textwrap::wrap,
};
use serde_json::Value;

fn s(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

fn golden() -> Value {
    serde_json::from_str(include_str!("golden/pickup_golden.json")).unwrap()
}

#[test]
fn text_wraps_in_the_same_places_as_pythons_textwrap() {
    let g = golden();
    let cases = g["wrap"].as_array().unwrap();
    assert!(cases.len() > 400);
    for c in cases {
        let want: Vec<String> = c[2].as_array().unwrap().iter().map(s).collect();
        assert_eq!(wrap(c[0].as_str().unwrap(), c[1].as_u64().unwrap() as usize), want, "{:?} at width {}", c[0], c[1]);
    }
}

fn receipt_of(v: &Value) -> PickupReceipt {
    PickupReceipt {
        receipt_number: s(&v["receipt_number"]),
        created_at: s(&v["created_at"]),
        cashier_name: v["cashier_name"].as_str().map(str::to_string),
        items: v["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| PickupItem {
                product_name: s(&i["product_name"]),
                quantity: i.get("quantity").and_then(Value::as_f64).unwrap_or(1.0),
                note: i["note"].as_str().map(str::to_string),
                unit: i["unit"].as_str().map(str::to_string),
            })
            .collect(),
    }
}

#[test]
fn pickup_tickets_come_out_the_same() {
    let g = golden();
    for c in g["tickets"].as_array().unwrap() {
        let settings: Values = c["settings"].as_object().unwrap().iter().map(|(k, v)| (k.clone(), s(v))).collect();
        let width = c["width"].as_u64().unwrap() as usize;
        let got: Vec<(String, String)> = format_pickup_lines(&receipt_of(&c["receipt"]), &settings, width).into_iter().map(|l| (l.text, l.kind.name().to_string())).collect();
        let want: Vec<(String, String)> = c["out"].as_array().unwrap().iter().map(|l| (s(&l[0]), s(&l[1]))).collect();
        assert_eq!(got, want, "receipt {} width {width} settings {}", c["receipt"]["receipt_number"], c["settings"]);
    }
    for c in g["order_number"].as_array().unwrap() {
        assert_eq!(order_number(c[0].as_str().unwrap()), s(&c[1]), "{}", c[0]);
    }
}
