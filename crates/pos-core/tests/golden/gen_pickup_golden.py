"""Writes pickup_golden.json: Python's textwrap.wrap and the pickup ticket for tricky names.
crates/pos-core/tests/pickup_golden.rs must reproduce every value.

Run from the Python app's repo:  PYTHONPATH=. python3 gen_pickup_golden.py pickup_golden.json
"""
import json, sys, textwrap
sys.path.insert(0, ".")
from utils.pickup_ticket import format_pickup_lines, DEFAULTS, order_number

TEXTS = ["plain words here", "COCA-COLA ZERO 500ML", "ALL-PURPOSE CLEANER", "7-UP", "T-SHIRT XL", "SEVENTEEN-SEVENTY-SEVEN",
         "a--b", "word--another--third", "--leading", "trailing--", "A-B-C-D-E-F", "ABC-DEF-GHI-JKL-MNO", "x" * 30,
         "AAAAAAAAAAAAAAAA-BBBBBBBBBBBBBBBB", "-------long-------", "tab\tseparated\twords", "multi  space   words",
         "new\nline\r\nand\rcr", "  leading and trailing  ", "", " ", "na\u00efve caf\u00e9 d\u00e9j\u00e0-vu-vu", "COCA-COLA-ZERO-SUGAR-500ML",
         "123-456-789 order", "UPPER-lower-MiXeD", "dog-1 cat-22", "it's well-known.", "e.g. state-of-the-art", "\u00fcber-cool \u00f1and\u00fa-\u00f1and\u00fa",
         "\u4e2d\u6587\u540d\u79f0\u5f88\u957f\u7684\u5546\u54c1\u540d\u79f0", "Bottle of water with a deliberately long name to test wrapping",
         "CHICKEN (LARGE) COMBO W/ FRIES & DRINK - SPICY", "ONE-TWO-THREE-FOUR-FIVE-SIX-SEVEN-EIGHT-NINE-TEN", "a-b-c d-e-f", "'quoted-word' \"dq-word\"",
         "end-", "-start", "mid - dash - spaced", "x-y", "xx-yy", "xx-y-zz", "10-20", "a1-b2-c3", "under_score-word under_score--word",
         "\t\ttabs first", "col1\tcol2\tcol3 and more text here"]
WIDTHS = [1, 3, 8, 10, 12, 16, 20, 24, 30, 38, 56]
out = {"wrap": [[t, w, textwrap.wrap(t, w, break_long_words=True)] for t in TEXTS for w in WIDTHS if w >= 1]}

NAMES = ["Chicken Combo", "Fries (large)", "Bottle of water with a deliberately long name to test wrapping", "COCA-COLA ZERO 500ML",
         "ALL-PURPOSE CLEANER SPRAY 750ML", "x" * 40, "SEVENTEEN-SEVENTY-SEVEN", "a--b--c", ""]
RECEIPTS = []
for num in ["T01-0041", "#7", "ABC", "", "A-B-C-12", "01-0005 ", "T01-"]:
    RECEIPTS.append({"receipt_number": num, "created_at": "2026-11-16 14:03:22", "cashier_name": "Test",
                     "items": [{"product_name": n, "quantity": q} for n, q in zip(NAMES, [2, 1, 3, 0.5, 2.25, 10, 1.5, 4, 1])]})
RECEIPTS.append({"receipt_number": "T01-0100", "created_at": "2026-11-16T09:05:00", "cashier_name": None, "items": [{"product_name": "TEA", "quantity": 1}]})
RECEIPTS.append({"receipt_number": "T01-0101", "created_at": "garbage", "cashier_name": "", "items": []})
RECEIPTS.append({"receipt_number": "T01-0102", "created_at": "2026-11-16 14:03", "cashier_name": "A", "items": [{"product_name": "NOTED", "quantity": 1, "note": "  no onions  "}, {"product_name": "NOTE2", "quantity": 2, "note": ""}, {"product_name": "NOQTY"}]})
RECEIPTS.append({"receipt_number": "T01-0103", "created_at": "2026-11-16 14:03:22", "cashier_name": "Z", "items": [{"product_name": "BIG", "quantity": 1000000.5}, {"product_name": "SMALL", "quantity": 0.001}, {"product_name": "THIRD", "quantity": 0.3333333}]})
RECEIPTS.append({"receipt_number": "T01-0104", "created_at": "2026-12-20 14:03:22", "cashier_name": "W", "items": [{"product_name": "CHICKEN BACK", "quantity": 2.35, "unit": "lb"}, {"product_name": "A WEIGHED PRODUCT WITH A VERY LONG NAME THAT WRAPS", "quantity": 0.5, "unit": "kg"}, {"product_name": "BREAD", "quantity": 2}]})
SETTINGS = [dict(DEFAULTS), {**DEFAULTS, "pickup_title": ""}, {**DEFAULTS, "pickup_title": "  ORDER READY  ", "pickup_show_cashier": "1"},
            {**DEFAULTS, "pickup_show_time": "0", "pickup_bold_items": "0"}, {**DEFAULTS, "pickup_show_cashier": "1", "pickup_show_time": "0", "pickup_title": ""}]
tickets = []
for ri, r in enumerate(RECEIPTS):
    for si, s in enumerate(SETTINGS):
        for width in ((10, 16, 24, 32, 42, 56) if (ri + si) % 2 == 0 else (16, 38)):
            lines = format_pickup_lines(r, s, width)
            tickets.append({"receipt": r, "settings": s, "width": width, "out": [list(x) for x in lines]})
out["tickets"] = tickets
out["order_number"] = [[r["receipt_number"], order_number(r)] for r in RECEIPTS]
json.dump(out, open(sys.argv[1], "w", encoding="utf-8"), ensure_ascii=False, separators=(",", ":"))
print({k: len(v) for k, v in out.items()})
