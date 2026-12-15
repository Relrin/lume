/**
 * Putting the plugins' items in the top bar in an order of the user's own.
 *
 * An item is dragged along its part of the bar: the others make room where it would go,
 * and letting go there puts it there. The order is kept in the settings, as the ids of
 * the items, leftmost first, so every window shows it and it outlasts a restart. Items
 * the order does not name, such as those of a plugin installed since, follow the ones
 * it does in the order their plugins give them.
 *
 * Only the item in hand and the ones it passes are moved while it is dragged, through
 * their style objects, so a drag renders nothing until it is let go.
 */

import type { ConfigView } from "../core/types.ts";
import { DRAG_START_PX } from "../tuning.ts";

/** The setting the order is kept in. */
export const TOP_BAR_ORDER = "window.top-bar-order";

/**
 * Where the items the order names are put among an item's place's others: before every
 * order a plugin may give, in the order named.
 */
const NAMED_FIRST = -1_000_000;

/** How long the items take to settle where they go, in milliseconds. */
const SETTLE_MS = 180;

/** The order the user put the top bar's items in, by their ids, leftmost first. */
export function savedOrder(view: ConfigView | null): readonly string[] {
  // A view may leave out a table whose settings are all as they come.
  const window = view?.config.window as { readonly "top-bar-order"?: unknown } | undefined;
  const order = window?.["top-bar-order"];
  return Array.isArray(order) ? order.filter((id): id is string => typeof id === "string") : [];
}

/** Each named item's place in an order, for the items to be sorted by. */
export function ranks(order: readonly string[]): ReadonlyMap<string, number> {
  const ranked = new Map<string, number>();
  order.forEach((id, index) => {
    if (!ranked.has(id)) ranked.set(id, NAMED_FIRST + index);
  });
  return ranked;
}

/**
 * The order to keep once the items of one place are in `ids`' order: theirs, then
 * everything the saved order named that is not among them, as it was.
 */
export function withPlace(saved: readonly string[], ids: readonly string[]): string[] {
  const moved = new Set(ids);
  return [...ids, ...saved.filter((id) => !moved.has(id))];
}

/** `ids` with the one at `from` put at `to`. */
export function moved(ids: readonly string[], from: number, to: number): string[] {
  const next = [...ids];
  const [id] = next.splice(from, 1);
  if (id !== undefined) next.splice(Math.max(0, Math.min(to, next.length)), 0, id);
  return next;
}

/** The items a place of the bar shows, as its elements, in the order they are drawn. */
function itemsIn(place: HTMLElement): HTMLElement[] {
  return [...place.children].filter(
    (child): child is HTMLElement =>
      child instanceof HTMLElement && child.dataset["status"] !== undefined,
  );
}

/** What dragging needs from the bar's place it happens in. */
export interface ReorderServices {
  /**
   * Puts the place's items in this order, by their ids; `lefts` is where each was drawn
   * when it was let go, for them to settle from once they are in their places.
   */
  put(ids: readonly string[], lefts: ReadonlyMap<string, number>): void;
}

/**
 * Starts following a press on a plugin's item in `place`: once the pointer has moved
 * far enough along the bar, the item is dragged, and the press is no longer a click.
 */
export function pressItem(
  place: HTMLElement,
  event: PointerEvent,
  services: ReorderServices,
): void {
  if (event.button !== 0) return;
  const target = (event.target as Element).closest<HTMLElement>("[data-status][data-plugin]");
  if (target === null || target.parentElement !== place) return;
  const items = itemsIn(place);
  const from = items.indexOf(target);
  if (from < 0 || items.length < 2) return;

  const rects = items.map((item) => item.getBoundingClientRect());
  const start = rects[from];
  const first = rects[0];
  const last = rects[rects.length - 1];
  if (start === undefined || first === undefined || last === undefined) return;
  // How far the items it passes move to make room for it: as far as from its place to
  // the next one's, gaps and margins and all.
  const next = rects[from + 1];
  const before = rects[from - 1];
  const room =
    next !== undefined
      ? next.left - start.left
      : before !== undefined
        ? start.right - before.right
        : start.width;
  const centres = rects.map((rect) => rect.left + rect.width / 2);
  const x0 = event.clientX;
  const pointer = event.pointerId;
  let dragging = false;
  let to = from;

  const placeOthers = () => {
    items.forEach((item, index) => {
      if (index === from) return;
      const shift =
        from < to && index > from && index <= to
          ? -room
          : to < from && index >= to && index < from
            ? room
            : 0;
      item.style.transform = shift === 0 ? "" : `translateX(${shift}px)`;
    });
  };

  const onMove = (move: PointerEvent) => {
    if (move.pointerId !== pointer) return;
    const dx = move.clientX - x0;
    if (!dragging) {
      if (Math.abs(dx) < DRAG_START_PX) return;
      dragging = true;
      place.dataset["reordering"] = "true";
      target.dataset["dragging"] = "true";
    }
    // The item stays within its part of the bar.
    const along = Math.max(first.left - start.left, Math.min(last.right - start.right, dx));
    target.style.transform = `translateX(${along}px)`;
    const centre = start.left + start.width / 2 + along;
    // It passes an item once its middle reaches the item's: held at either end of the
    // bar it has passed the item there.
    to = centres.filter(
      (at, index) => (index < from && at < centre) || (index > from && at <= centre),
    ).length;
    placeOthers();
  };

  const finish = (dropped: boolean) => {
    window.removeEventListener("pointermove", onMove, true);
    window.removeEventListener("pointerup", onUp, true);
    window.removeEventListener("pointercancel", onCancel, true);
    window.removeEventListener("keydown", onKey, true);
    if (!dragging) return;
    // The click that ends the press is the drag's, not the item's.
    const swallow = (click: MouseEvent) => {
      click.stopPropagation();
      click.preventDefault();
    };
    window.addEventListener("click", swallow, { capture: true, once: true });
    setTimeout(() => window.removeEventListener("click", swallow, true), 0);
    delete place.dataset["reordering"];
    delete target.dataset["dragging"];
    const ids = items.map((item) => item.dataset["status"] ?? "");
    const lefts = new Map(
      items.map((item, index) => [ids[index] ?? "", item.getBoundingClientRect().left]),
    );
    for (const item of items) item.style.transform = "";
    if (!dropped || to === from) {
      // Back where it was: everything slides home.
      settle(place, lefts);
      return;
    }
    services.put(moved(ids, from, to), lefts);
  };
  const onUp = (up: PointerEvent) => {
    if (up.pointerId === pointer) finish(true);
  };
  const onCancel = (cancel: PointerEvent) => {
    if (cancel.pointerId === pointer) finish(false);
  };
  const onKey = (key: KeyboardEvent) => {
    if (key.key !== "Escape" || !dragging) return;
    key.stopPropagation();
    key.preventDefault();
    finish(false);
  };
  window.addEventListener("pointermove", onMove, true);
  window.addEventListener("pointerup", onUp, true);
  window.addEventListener("pointercancel", onCancel, true);
  window.addEventListener("keydown", onKey, true);
}

/**
 * Slides the items of a place from where they were drawn, `lefts` by their ids, to
 * where they are now. Called before the page is painted, once they are in their places.
 */
export function settle(place: HTMLElement, lefts: ReadonlyMap<string, number>): void {
  const still = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  for (const item of itemsIn(place)) {
    const was = lefts.get(item.dataset["status"] ?? "");
    if (was === undefined) continue;
    const by = was - item.getBoundingClientRect().left;
    if (Math.abs(by) < 0.5 || still) continue;
    item.animate([{ transform: `translateX(${by}px)` }, { transform: "translateX(0)" }], {
      duration: SETTLE_MS,
      easing: "cubic-bezier(0.23, 1, 0.32, 1)",
    });
  }
}
