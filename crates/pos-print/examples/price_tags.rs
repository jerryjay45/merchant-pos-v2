//! A sample sheet to print and measure: `cargo run -p pos-print --example price_tags [folder]`.

use std::path::PathBuf;

use pos_core::labels::{discount_tiers, LabelOptions, LabelProduct, Paper};

fn main() {
    let folder = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| ".".into()));
    let item = |name: &str, cents, unit: Option<&str>, gct, discounts: &[(f64, f64)]| LabelProduct {
        name: name.into(),
        barcode: "7501031311309".into(),
        price_cents: cents,
        unit: unit.map(Into::into),
        gct,
        tiers: discount_tiers(cents, discounts),
    };
    let job = [
        (item("GRACE CORNED BEEF 198G", 46_700, None, true, &[(3.0, 5.0), (12.0, 10.0)]), 2),
        (item("SERGE COOL FRUIT ORANGE PASSION DRINK 200ML", 4_800, None, true, &[(3.0, 5.0)]), 2),
        (item("FLOUR POUND", 8_000, Some("lb"), false, &[]), 2),
        (item("1 BAG FLOUR 45KG", 773_600, None, false, &[]), 24),
    ];
    let options = LabelOptions { show_barcode: true, second_tier: true, ..Default::default() };
    for paper in Paper::ALL {
        let path = folder.join(format!("price-tags-sample-{paper:?}.pdf").to_lowercase());
        match pos_print::labels::save_pdf(&path, &job, paper, 3, options, "$") {
            Ok(pages) => println!("{} ({pages} sheets)", path.display()),
            Err(e) => eprintln!("{}: {e}", path.display()),
        }
    }
}
