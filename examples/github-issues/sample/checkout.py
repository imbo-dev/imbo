from coupons import discount


def to_pay(items, code=None):
    amount = sum(item["price"] * item["count"] for item in items)
    return amount - (discount(code, amount) if code else 0)
