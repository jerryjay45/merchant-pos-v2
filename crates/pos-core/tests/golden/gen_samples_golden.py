"""Writes samples_golden.json: the Python sample/preview lines for every kind, a few layouts and
business details. crates/pos-core/tests/samples_golden.rs must reproduce them.

Run from the Python app's repo:  PYTHONPATH=. python3 gen_samples_golden.py samples_golden.json
"""
import json, sys
sys.path.insert(0, ".")
import utils.receipt_formatter as rf
from utils.receipt_layout import Layout
from utils.receipt_samples import preview_lines, sample_biz, REPORT_KINDS
from datetime import datetime as _dt
import utils.receipt_samples as samples

samples.gct_rate = lambda: 0.165  # the sample sale reads the shop's rate from its database


class FakeDT(_dt):
    @classmethod
    def now(cls, tz=None):
        return cls(2026, 12, 8, 17, 5, 9)


rf.datetime = FakeDT
CUR = {"layout": Layout()}
rf._layout = lambda: CUR["layout"]
rf.get_width = lambda: CUR["layout"].width


def lay(**kw):
    L = Layout()
    for k, v in kw.items():
        setattr(L, k, v)
    return L


LAYOUTS = [lay(), lay(columns=32, escpos=True, heading_size="double"), lay(columns=48, margin=4, show_phone=False, header_extra=["Welcome"], footer_extra=["Come again"]),
           lay(columns=56)]
REALS = [{}, {"name": "My Business"}, {"name": "JOHN'S STORE", "address": "12 MAIN ST", "phone": "", "tax_id": "ABC", "subtitle": "BRANCH", "receipt_footer": "Bye!"}]
out = []
for kind in ("sale", "void", "refund") + REPORT_KINDS:
    for li, L in enumerate(LAYOUTS):
        for ri, real in enumerate(REALS):
            if (li + ri) % 2 and kind not in ("sale", "report_full"):
                continue
            CUR["layout"] = L
            b = sample_biz(real)
            lines = preview_lines(kind, real, "$" if li != 1 else "J$")
            out.append({"kind": kind, "layout": {"columns": L.columns, "margin": L.margin, "escpos": L.escpos, "heading_size": L.heading_size,
                        "show_phone": L.show_phone, "header_extra": L.header_extra, "footer_extra": L.footer_extra, "width": L.width},
                        "real": real, "biz": b, "currency": "$" if li != 1 else "J$", "out": [list(x) for x in lines]})
json.dump(out, open(sys.argv[1], "w", encoding="utf-8"), ensure_ascii=False, separators=(",", ":"))
print(len(out))
