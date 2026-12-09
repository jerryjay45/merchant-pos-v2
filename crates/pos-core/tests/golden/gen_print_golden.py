"""Writes print_golden.json: what the Python app's printing helpers return for a spread of inputs.
The Rust tests (crates/pos-core/tests/print_golden.rs) must reproduce every value exactly.

Run from the Python app's repo (needs `pip install python-escpos`):
    PYTHONPATH=. python3 /path/to/gen_print_golden.py /path/to/print_golden.json
"""
import json, sys, itertools
sys.path.insert(0, ".")
from utils.receipt_layout import (validate_value, layout_from_values, columns_from_settings, fold_text,
                                  finalize_lines, setup_code, SPEC, HARDWARE_DEFAULTS, SHARED_DEFAULTS, Layout)
from utils.printer_capabilities import columns_for_width_mm, check_queue
from utils.printer_profiles import PROFILES, matching_profile
from utils.escpos_builder import build_escpos_bytes, drawer_kick_bytes

out = {}

# 1. validate_value
vals = {
    "receipt_paper_width_mm": ["76", " 80 ", "29", "121", "abc", "", "57.9", "1e2", "nan", "-0.5", "30", "120"],
    "receipt_columns": ["", "  ", "38", "15", "81", "16", "80", "40.9", "x"],
    "receipt_left_margin": ["0", "10", "11", "-1", "3"],
    "receipt_feed_lines": ["", "0", "20", "21", "7", "x"],
    "receipt_form_feed": ["1", "0", "true", "TRUE", " Yes ", "on", "off", "no", "", "maybe", "2"],
    "receipt_printer_mode": ["raw", "raster", "Raw", "pdf", ""],
    "receipt_font": ["a", "b", "c", ""],
    "receipt_raster_font_pt": ["", "4", "5", "14", "15"],
    "receipt_heading_size": ["normal", "tall", "double", "huge"],
    "receipt_total_size": ["normal", "tall", "double"],
    "receipt_copies": ["1", "5", "0", "6", "2.7"],
    "receipt_divider": ["-", "=", "*", "_", ".", "~", "#", ""],
    "receipt_printer_name": ["", "  EPSON TM-U220  ", "x" * 200, "x" * 201],
    "receipt_header_extra": ["", "one", "one\ntwo  \n\n\n", "a\r\nb", "1\n2\n3\n4", "1\n2\n3\n4\n5", "x" * 60, "x" * 61, "  lead\n"],
    "no_such_key": ["1"],
}
out["validate"] = [[k, v, list(validate_value(k, v))] for k, vs in vals.items() for v in vs]

# 2. columns
out["columns_for_width"] = [[w, columns_for_width_mm(w)] for w in [57, 70, 76, 80, 102, 56, 58, 60, 65, 73, 78, 90, 100, 110, 30, 120, "76", "x", None, 57.0, 75.9]]
out["columns_from_settings"] = [[w, o, f, columns_from_settings(w, o, f)] for w, o, f in
                                [("76", "", "a"), ("76", "", "b"), ("80", "", "b"), ("57", "", "b"), ("", "", "a"), ("", "", "b"),
                                 ("76", "38", "b"), ("76", "17", "a"), ("76", "15", "a"), ("x", "", "b"), ("102", "", "b"), ("58", " ", "a")]]

# 3. layouts from settings dicts
def lay(d):
    L = layout_from_values(d)
    return {"columns": L.columns, "margin": L.margin, "feed_lines": L.feed_lines, "form_feed": L.form_feed, "divider": L.divider,
            "escpos": L.escpos, "font": L.font, "heading_size": L.heading_size, "total_size": L.total_size, "raster_pt": L.raster_pt,
            "show_address": L.show_address, "show_phone": L.show_phone, "show_trn": L.show_trn, "show_cashier": L.show_cashier,
            "header_extra": L.header_extra, "footer_extra": L.footer_extra, "width": L.width}
sets = [
    {},
    {"receipt_printer_mode": "raster", "receipt_font": "b", "receipt_paper_width_mm": "80"},
    {"receipt_printer_mode": "raw", "receipt_printer_escpos": "0", "receipt_font": "b", "receipt_paper_width_mm": "80", "receipt_columns": ""},
    {"receipt_printer_escpos": "1", "receipt_font": "a", "receipt_paper_width_mm": "57", "receipt_columns": "", "receipt_feed_lines": "", "receipt_form_feed": "1"},
    {"receipt_columns": "20", "receipt_left_margin": "10", "receipt_printer_escpos": "1"},
    {"receipt_left_margin": "9", "receipt_columns": "40", "receipt_printer_escpos": "0"},
    {"receipt_heading_size": "double", "receipt_total_size": "tall", "receipt_divider": "=", "receipt_raster_font_pt": "9"},
    {"receipt_heading_size": "bogus", "receipt_total_size": "bogus", "receipt_divider": "#", "receipt_raster_font_pt": "99"},
    {"receipt_show_address": "0", "receipt_show_phone": "0", "receipt_show_trn": "0", "receipt_show_cashier": "0",
     "receipt_header_extra": "Welcome\nOpen 9-5", "receipt_footer_extra": "Thank you\n\nCome again"},
    {"receipt_header_extra": "   ", "receipt_footer_extra": "\n"},
    {"receipt_feed_lines": "bad", "receipt_form_feed": "0", "receipt_left_margin": "bad"},
]
out["layouts"] = [[d, lay(d)] for d in sets]

# 4. folding
samples = ["plain", "caf\u00e9", "\u2014 dash \u2013 en", "5 \u00d7 3 \u2264 4", "\u20ac10 \u00a35 \u00bd", "\u201cquoted\u201d \u2018x\u2019", "\u2022 bullet \u00b7 dot",
           "\u00a0nbsp", "na\u00efve \u00f1 \u00fc", "\u4e2d\u6587", "\u00ae \u2122", "\u2192 \u2713 \u26a0", "\u00e0\u00e8\u00ec", "\u2588\u2591", "\u1e9e"]
out["fold"] = [[s, t, fold_text(s, t)] for s in samples for t in ("ascii", "cp437", None)]

# 5. finalize_lines
base = [("  BIZ NAME  ", "biz_name"), ("12 MAIN ST", "normal"), ("-" * 20, "div"), ("ITEM        1.00", "normal"),
        ("TOTAL      9.00", "total"), ("*** VOID ***", "title"), ("caf\u00e9 \u2014 ok", "normal"), ("", "normal"), ("  ", "normal")]
def layd(**kw):
    L = Layout(); [setattr(L, k, v) for k, v in kw.items()]; return L
fin = []
for kw, fo, mo, fd in [
    (dict(feed_lines=None, margin=0, divider="-"), "unset", "unset", "ascii"),
    (dict(feed_lines=3, margin=2, divider="="), "unset", "unset", "cp437"),
    (dict(feed_lines=0, margin=0, divider="*"), "unset", "unset", None),
    (dict(feed_lines=5, margin=0, divider="-"), 1, 4, "ascii"),
    (dict(feed_lines=None, margin=3, divider="~"), None, 0, "cp437"),
]:
    L = layd(**kw)
    kwargs = {"fold": fd}
    if fo != "unset": kwargs["feed_override"] = fo
    if mo != "unset": kwargs["margin_override"] = mo
    res = finalize_lines(base, L, **kwargs)
    fin.append({"layout": kw, "feed_override": None if fo == "unset" else ["set", fo], "margin_override": None if mo == "unset" else ["set", mo],
                "fold": fd, "lines": [list(x) for x in base], "out": [list(x) for x in res]})
out["finalize"] = fin

# 6. ESC/POS
lines_a = [("BIZ NAME", "biz_name"), ("12 MAIN ST", "normal"), ("-" * 10, "div"), ("ITEM 1.00", "normal"), ("TOTAL 9.00", "total"), ("*** VOID ***", "title"), ("thanks", "normal")]
lines_b = [("caf\u00e9 \u00a3 \u00bd \u00f1 \u2588", "normal"), ("  ", "biz_name"), ("", "title")]
esc = []
for lines in (lines_a, lines_b, [], [("only", "normal")], [("T", "title")], [("BIG", "biz_name")]):
    for cut, font, heading, total in itertools.product((True, False), ("a", "b"), ("normal", "tall", "double"), ("normal", "tall")):
        b = build_escpos_bytes(lines, cut, font=font, heading=heading, total=total)
        esc.append({"lines": [list(x) for x in lines], "cut": cut, "font": font, "heading": heading, "total": total, "hex": b.hex()})
out["escpos"] = esc
out["kick"] = [[p, drawer_kick_bytes(p).hex()] for p in (2, 5, 0, 3)]

# 7. setup codes + profiles
codes = []
for d in sets + [{"receipt_printer_name": "X"}, {"receipt_printer_name": "Y"}]:
    codes.append([d, setup_code(d)])
out["setup_code"] = codes
out["profiles"] = [[p["id"], p["name"], p["description"], p["values"]] for p in PROFILES]
vals_for = lambda p: dict(p["values"])
match = []
for p in PROFILES:
    match.append([vals_for(p), matching_profile(vals_for(p))])
    v = vals_for(p); v["receipt_feed_lines"] = "9"; match.append([v, matching_profile(v)])
    v = vals_for(p); v["receipt_columns"] = "33"; match.append([v, matching_profile(v)])
match.append([{}, matching_profile({})])
out["matching_profile"] = match

# 8. queue checks
qs = [{"name": "EPSON TM", "driver": "EPSON TM-T88 Receipt", "port": "USB001"},
      {"name": "Text Printer", "driver": "Generic / Text Only", "port": "LPT1:"},
      {"name": "Gen2", "driver": "generic something", "port": ""},
      {"name": "NoDriver", "driver": "", "port": ""}]
chk = []
for name, mode, queues in [("", "raw", qs), ("  ", "raster", qs), ("missing", "raw", qs), ("missing", "raw", []), ("epson tm", "raw", qs),
                           ("EPSON TM", "raster", qs), ("Text Printer", "raster", qs), ("text printer", "raw", qs),
                           ("Gen2", "raw", qs), ("Gen2", "raster", qs), ("NoDriver", "raw", qs), ("NoDriver", "raster", qs)]:
    chk.append([name, mode, queues, [list(x) for x in check_queue(name, mode, queues)]])
out["check_queue"] = chk

json.dump(out, open(sys.argv[1], "w", encoding="utf-8"), ensure_ascii=False, indent=1, sort_keys=False)
print({k: len(v) for k, v in out.items()})
