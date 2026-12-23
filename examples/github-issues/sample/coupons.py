"""Coupon codes. Amounts are in cents."""

COUPONS = {
    "SAVE10": {"kind": "percent", "value": 10},
    "MINUS5": {"kind": "fixed", "value": 500},
}


def discount(code, amount):
    coupon = COUPONS.get(code.strip().upper())
    if coupon is None:
        return 0
    if coupon["kind"] == "fixed":
        return min(coupon["value"], amount)
    return percent(coupon["value"], amount)


def percent(value, amount):
    # At least 10.00, so that a coupon is worth using.
    return min(max(amount * value // 100, 1000), amount)
