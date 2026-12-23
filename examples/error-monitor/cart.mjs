import { price } from "./prices.mjs";

export function add(cart, sku) {
  cart.push({ sku, price: price(sku) });
}

// Kept in the cart so that the page can offer to put it back.
export function remove(cart, sku) {
  const i = cart.findIndex((item) => item.sku === sku);
  if (i >= 0) cart[i] = { sku, removed: true };
}

export function total(cart) {
  return cart.reduce((sum, item) => sum + item.price.cents, 0) / 100;
}
