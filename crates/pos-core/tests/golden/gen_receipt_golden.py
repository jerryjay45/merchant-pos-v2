"""Writes receipt_golden.json: the lines the Python formatter produces for a spread of receipts,
widths, business details and layouts. crates/pos-core/tests/receipt_golden.rs must reproduce them.

Run from the Python app's repo (needs `pip install python-escpos`):
    PYTHONPATH=. python3 /path/to/gen_receipt_golden.py /path/to/receipt_golden.json
"""
import json, sys, itertools
sys.path.insert(0, ".")
import utils.receipt_formatter as rf
from utils.receipt_layout import Layout
from datetime import datetime as _dt
from core.db_users import session_label


class FakeDT(_dt):
    @classmethod
    def now(cls, tz=None):
        return cls(2026, 12, 8, 17, 5, 9)


rf.datetime = FakeDT
CUR = {"layout": Layout()}
rf._layout = lambda: CUR["layout"]


def lay(**kw):
    L = Layout()
    for k, v in kw.items():
        setattr(L, k, v)
    return L


def lay_json(L):
    return {"escpos": L.escpos, "heading_size": L.heading_size, "show_address": L.show_address, "show_phone": L.show_phone,
            "show_trn": L.show_trn, "show_cashier": L.show_cashier, "header_extra": L.header_extra, "footer_extra": L.footer_extra}


LAYOUTS = [
    lay(),
    lay(escpos=True, heading_size="double"),
    lay(show_address=False, show_phone=False, show_trn=False, show_cashier=False,
        header_extra=["Welcome to our shop - open 9 to 5 daily", "Free parking"], footer_extra=["Returns within 7 days with receipt", ""]),
]

BIZ = [
    {"name": "MY STORE", "address": "1 MAIN STREET, PORTMORE", "phone": "876-555-0100", "tax_id": "123-456-789", "subtitle": ""},
    {"name": "JOHN'S SUPERMARKET\nPORTMORE BRANCH WITH A VERY LONG NAME THAT NEEDS WRAPPING", "subtitle": "Open late   every day",
     "address": "12 MAIN STREET\n\nPORTMORE, ST. CATHERINE JAMAICA WEST INDIES", "phone": "876-555-0100", "tax_id": "ABC-123",
     "receipt_footer": "Thanks!\nCome again soon, we appreciate you very much"},
    {"name": "", "address": "", "phone": "", "tax_id": "", "subtitle": "", "receipt_footer": ""},
]


def item(name, qty, price, gct=0.0, disc=0.0, unit=None):
    return {"unit": unit, "product_name": name, "quantity": qty, "unit_price": price, "line_total": round(qty * price, 2), "discount_amount": disc, "gct_amount": gct}


def rcpt(num, when, method, items, **kw):
    sub = sum(i["line_total"] for i in items)
    gct = sum(i["gct_amount"] for i in items)
    r = {"receipt_number": num, "created_at": when, "payment_method": method, "cashier_name": "SAMPLE CASHIER", "status": "completed",
         "gct_rate": 0.165, "subtotal": sub, "gct_amount": gct, "discount_amount": 0.0, "total": sub + gct, "items": items,
         "cash_tendered": None, "change_given": None, "card_amount": None}
    r.update(kw)
    return r


SAMPLE_ITEMS = [item("JUICE BOX 200ML", 2, 250.0), item("POST HONEY BUNCHES OF OATS W/CINNAMON 14.5 OZ", 1, 2000.0, disc=100.0), item("BREAD", 3, 600.0)]
RECEIPTS = {
    "cash": rcpt("01-0001", "2026-10-16 10:30:00", "cash", SAMPLE_ITEMS, cashier_name="SAMPLE CASHIER", subtotal=4300.0, discount_amount=100.0, total=4200.0, cash_tendered=5000.0, change_given=800.0),
    "card": rcpt("01-0002", "2026-10-16 11:05:00", "card", [item("JUICE BOX 200ML", 1, 250.0), item("BREAD", 2, 600.0, gct=145.5)]),
    "split": rcpt("01-0003", "2026-10-16T14:20:00", "split", [item("RICE 2LB", 2, 380.0), item("DISH SOAP 500ML", 1, 450.0, 58.7)], cash_tendered=500.0, card_amount=760.0, change_given=10.5),
    "big": rcpt("T01-0042", "2026-10-16 09:00:00", "cash", [item("FROZEN FOODS & MEATS DEPT CHICKEN BACKS 40LB CASE", 3, 1234567.5, 100000.0, 5000.0), item("X", 1, 1234567.89)],
                cash_tendered=99999999.0, change_given=12345.67, discount_amount=5000.0),
    "frac": rcpt("01-0004", "2026-10-16 17:59:59", "Cash", [item("CHEESE BY WEIGHT", 0.5, 1850.0), item("SUGAR LOOSE", 2.25, 140.0), item("A VERY LONG PRODUCT NAME WITHOUTSPACESANDEVENLONGERTHANTHEPAPER", 1, 5.0)], cash_tendered=3000.0, change_given=1800.0),
    "nocashier": rcpt("01-0005", "garbage-date", "card", [item("TEA", 1, 99.99)], cashier_name=None),
    "longcashier": rcpt("01-0006", "2026-02-29 10:00:00", "cash", [item("TEA", 1, 99.99)], cashier_name="MARIA ELIZABETH VANESSA GONSALVES-BROWNE", cash_tendered=100.0, change_given=0.01),
    "rounding": rcpt("01-0007", "2026-12-31", "cash", [item("ODD", 1, 0.125), item("ODD2", 1, 2.675), item("ODD3", 3, 1.005), item("NEG", 1, -4.5)], cash_tendered=0.0, change_given=0.0),
}
RECEIPTS["weighed"] = rcpt("01-0008", "2026-12-20 10:00:00", "cash", [item("CHICKEN BACK", 2.35, 180.0, unit="lb"), item("OXTAIL", 0.5, 1900.0, 156.75, unit="kg"), item("BREAD", 2, 600.0),
    item("A WEIGHED PRODUCT WITH A VERY LONG NAME THAT WRAPS", 1234.125, 99.99, unit="lb")], cash_tendered=200000.0, change_given=1.0, gct_rate=0.15)
RECEIPTS["norate"] = rcpt("01-0011", "2026-12-20 11:00:00", "card", [item("TEA", 1, 99.99)], gct_rate=None)

cases = []


def add(fn, args, L, width, currency, out):
    cases.append({"fn": fn, "args": args, "layout": lay_json(L), "width": width, "currency": currency, "out": [list(x) for x in out]})


# ---- sale
for width in (32, 38, 40, 42, 56):
    for name, r in RECEIPTS.items():
        CUR["layout"] = LAYOUTS[0]
        add("sale", {"receipt": r, "biz": BIZ[0]}, LAYOUTS[0], width, "$", rf.format_sale_lines(r, BIZ[0], "$", width))
for width in (32, 38, 42):
    for bi, b in enumerate(BIZ):
        for li, L in enumerate(LAYOUTS):
            for name in ("cash", "big"):
                CUR["layout"] = L
                add("sale", {"receipt": RECEIPTS[name], "biz": b}, L, width, "J$" if li == 1 else "$", rf.format_sale_lines(RECEIPTS[name], b, "J$" if li == 1 else "$", width))

# ---- void and refund
REASONS = ["", "Customer changed mind", "The customer came back after an hour because the item was damaged and they wanted their money back right away"]
BYS = ["", "SAMPLE SUPERVISOR", "ELIZABETH VANESSA GONSALVES-BROWNE (MANAGER ON DUTY)"]
for width in (32, 38, 56):
    for bi, b in enumerate(BIZ):
        for L in LAYOUTS[:2]:
            CUR["layout"] = L
            for reason, by in zip(REASONS, BYS):
                r = RECEIPTS["cash"] if reason != REASONS[2] else RECEIPTS["frac"]
                if reason == REASONS[1]:
                    r = RECEIPTS["weighed"]
                add("void", {"receipt": r, "biz": b, "voided_by": by, "reason": reason}, L, width, "$", rf.format_void_lines(r, b, by, reason, "$", width))
                for rtype in (("full", "partial", "weird") if (width == 38 and bi == 0) else ("full", "partial")):
                    add("refund", {"receipt": r, "biz": b, "refund_amount": 500.0 if rtype != "full" else r["total"], "refund_type": rtype, "refunded_by": by, "reason": reason},
                        L, width, "$", rf.format_refund_lines(r, b, 500.0 if rtype != "full" else r["total"], rtype, by, reason, "$", width))
                    came = [{"product_name": "SERGE COOL FRUIT CHERRY PINE 200ML SINGLE BOTTLE", "quantity": 2, "line_amount": 110.0},
                            {"product_name": "FLOUR", "quantity": 0.5, "unit": "lb", "line_amount": 1234567.0}]
                    add("refund", {"receipt": r, "biz": b, "refund_amount": 110.0, "refund_type": rtype, "refunded_by": by, "reason": reason, "items": came},
                        L, width, "$", rf.format_refund_lines(r, b, 110.0, rtype, by, reason, "$", width, items=came))

# ---- session reports
def session(**kw):
    s = {"id": 12, "user_id": 1, "cashier_seq": 12, "status": "closed", "opened_at": "2026-10-16 08:00:00", "closed_at": "2026-10-16 16:45:00"}
    s.update(kw)
    return s

SESSIONS = [session(), session(status="open", closed_at=None, user_id=None, cashier_seq=None, id=7), session(user_id=23, cashier_seq=0, id=105, closed_at="", status="OPEN"),
            session(opened_at="2026-10-16 00:05:00", closed_at="2026-10-16 12:30:00"), session(opened_at="2026-10-16 22:00:00", closed_at="2026-10-17 06:00:00")]
recs = [RECEIPTS["cash"], RECEIPTS["card"], RECEIPTS["split"], rcpt("01-0009", "2026-10-16 15:00:00", "cash", [item("BREAD", 2.5, 600.0)], status="voided"),
        rcpt("01-0010", "2026-10-16 15:30:00", "card", SAMPLE_ITEMS[:1] + [item("BREAD", 1, 600.0)]), RECEIPTS["weighed"], rcpt("01-0012", "2026-10-16 16:00:00", "cash", [item("TEA", 1, 99.99)], status="refunded")]
MONEY = [None, {"gross": 9810.0, "refunds": 500.0, "gct_net": 204.2, "cash": 7000.0, "card": 2810.0, "exchanges": 0, "first_receipt": "01-0001", "last_receipt": "01-0005", "gct_rate": 0.165, "no_sale_opens": 3},
         {"gross": 10.0, "refunds": 25.5, "gct_net": 0.0, "cash": 10.0, "card": 0.0, "exchanges": 2, "first_receipt": "T01-0007", "last_receipt": "T01-0007", "gct_rate": None}]
REFUNDS = [{"receipt_number": "01-0001", "amount": 500.0, "reason": "A very long reason that goes on and on past thirty characters", "by_name": "MARIA ELIZABETH VANESSA GONSALVES-BROWNE"},
           {"receipt_number": "01-0002", "amount": 5.0, "reason": None, "by_name": ""}]
PAID = [{"kind": "paid_out", "amount": 300.0, "reason": "Ice", "recorded_by_name": "SAMPLE SUPERVISOR"},
        {"kind": "safe_drop", "amount": 12000.0, "reason": "Evening drop to the back office safe as usual", "recorded_by_name": None}]
VOIDED = [{"receipt_number": "01-0004", "created_at": "2026-10-16 15:10:00", "total": 750.0, "reason": "Customer changed mind", "voided_at": "2026-10-16 15:12:00", "voided_by_name": "MARIA ELIZABETH VANESSA GONSALVES-BROWNE"},
          {"receipt_number": "T01-0123456", "created_at": "2026-10-16 15:50:00", "total": 12345678.9, "reason": "A very long reason that goes on and on and on past thirty characters"},
          {"receipt_number": "01-0006", "created_at": "2026-10-16 16:10:00", "total": 5.0, "reason": None}]
GROUPS = [{"group_name": "GROCERY", "item_count": 12, "total_sales": 4200.0}, {"group_name": "FROZEN FOODS & MEATS DEPARTMENT NORTH WING", "item_count": 80.5, "total_sales": 3940000.0},
          {"group_name": "BEVERAGES", "item_count": 3, "total_sales": 4200.0}]
TOTALS = [
    {"transaction_count": 5, "voided_count": 1, "refunded_count": 0, "total_sales": 9810.0, "total_gct": 204.2, "total_discount": 100.0},
    {"transaction_count": 0, "voided_count": 0, "refunded_count": 0, "total_sales": 0, "total_gct": 0, "total_discount": 0},
    {"transaction_count": 9, "voided_count": 3, "refunded_count": 2, "total_sales": None, "total_gct": None, "total_discount": None},
    {"transaction_count": 2, "voided_count": 1, "refunded_count": 0, "total_sales": 123456789.0, "total_gct": 1000.5, "total_discount": 0},
]
CASH = [
    None,
    {"float": 200.0, "cash_sales": 4200.0, "cash_refunds": 0, "is_open": False, "expected": 4400.0, "counted": 4400.0, "pending": False, "variance": 0.0, "counted_by": "SAMPLE SUPERVISOR"},
    {"float": 200.0, "cash_sales": 4200.0, "cash_refunds": 50.0, "paid_outs": 20.0, "safe_drops": 1000.0, "is_open": False, "expected": 3330.0, "counted": 3400.0, "pending": False, "variance": 70.0, "counted_by": "MARIA ELIZABETH VANESSA GONSALVES-BROWNE", "no_sale_opens": 3},
    {"float": 200.0, "cash_sales": 4200.0, "cash_refunds": 0, "is_open": False, "expected": 4400.0, "counted": 4300.5, "pending": False, "variance": -99.5, "no_sale_opens": 1},
    {"float": 0.0, "cash_sales": 0.0, "cash_refunds": 0, "is_open": True, "expected": 0.0, "counted": None, "pending": True},
    {"float": 100.0, "cash_sales": 10.0, "cash_refunds": 0, "is_open": False, "expected": 110.0, "counted": None, "pending": False, "count_on": True},
    {"float": 100.0, "cash_sales": 10.0, "cash_refunds": 0, "is_open": False, "expected": 110.0, "counted": None, "pending": False, "count_on": False},
]
# every report type with every cash-drawer variant (35 pairs), twice with different widths, sessions
# and totals: all widths, sessions, totals and layouts get used without writing a 1,260-case file
for rep_pass in (0, 1):
    for ri, rtype in enumerate(("x", "full", "products", "summary", "other")):
        for ci in range(7):
            width = (32, 38, 56)[(ri + ci + rep_pass) % 3]
            sess = SESSIONS[(ri + ci + rep_pass * 2) % 3]
            tot = TOTALS[(ri * 2 + ci + rep_pass) % 4]
            L = LAYOUTS[(ri + ci + rep_pass) % 3]
            CUR["layout"] = L
            b = BIZ[(ri + ci * 2 + rep_pass) % 3]
            withvoid = (ri + ci + rep_pass) % 2 == 0
            all_r = recs if (ci + rep_pass) % 2 == 0 else None
            args = {"session": sess, "totals": tot, "cashier_name": "SAMPLE CASHIER" if ci % 2 else "MARIA ELIZABETH VANESSA GONSALVES-BROWNE",
                    "biz": b, "opened_by": "SAMPLE SUPERVISOR" if (ri + rep_pass) % 2 == 0 else "", "closed_by": "SAMPLE SUPERVISOR" if rtype != "x" else "",
                    "report_type": rtype, "group_totals": GROUPS if (ci + rep_pass) % 2 == 0 else None,
                    "voided_receipts": VOIDED if withvoid else None, "all_receipts": all_r, "cash": CASH[ci]}
            money = MONEY[(ri + ci) % 3]
            args.update(money=money, refunds=REFUNDS if ci % 3 else None, paid_outs=PAID if ci % 2 else None)
            cash = CASH[ci]
            if cash and ri == 0:
                cash = dict(cash, blind=rep_pass == 0, cashier_count=None if rep_pass == 0 else 123.45)
            args["cash"] = cash
            out = rf.format_session_lines(sess, tot, args["cashier_name"], b, opened_by=args["opened_by"], closed_by=args["closed_by"], currency="$",
                                          report_type=rtype, group_totals=args["group_totals"], voided_receipts=args["voided_receipts"],
                                          all_receipts=all_r, width=width, cash=cash, money=money, refunds=args["refunds"], paid_outs=args["paid_outs"])
            add("session", args, L, width, "$", out)

labels = [[s, session_label(s)] for s in SESSIONS + [session(user_id=None, cashier_seq=3, id=9), session(user_id=5, cashier_seq=None, id=0)]]
json.dump({"cases": cases, "labels": labels, "now": "08/12/2026 17:05"}, open(sys.argv[1], "w", encoding="utf-8"), ensure_ascii=False, separators=(",", ":"))
from collections import Counter
print(Counter(c["fn"] for c in cases))
