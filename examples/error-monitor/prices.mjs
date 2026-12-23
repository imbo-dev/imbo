const PRICES = { tea: 450, mug: 1200, kettle: 3900 };

export function price(sku) {
  return { cents: PRICES[sku] ?? 0, currency: "EUR" };
}
