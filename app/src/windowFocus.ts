/** Where the keyboard is while a window is up.
 *
 * Every window of the editor — a dialog over its scrim, the phone's
 * drawer of menus, the feather and straighten panels laid over the
 * canvas — is a React component that mounts and unmounts, and none of
 * them said anything about focus: one opened from a menu left the caret
 * on the page's body and one opened by a chord left it on whatever was
 * under it, Tab walked out of it into the page behind, and closing it
 * dropped the caret on the body again. Rather than teach each of a dozen
 * windows the same three things, this watches the page for them:
 *
 * - A window that appears takes the focus, on its first field (or what
 *   it already focused itself, as Find and replace does).
 * - Tab and Shift+Tab go round inside a modal window and not out of it;
 *   it is marked `aria-modal`, so what is behind is not read either.
 * - A window that goes gives the focus back to what had it before —
 *   for a window opened from a menu row, what had it before the menus.
 */

/** A modal window: one over a scrim, which keeps the page behind it. */
const MODAL = ".modal-scrim [role=dialog], .sheet-scrim [role=dialog]";
/** A window that leaves the page reachable: it takes the focus when it
 * appears and gives it back when it goes, but Tab may leave it. */
const PANEL = ".straighten-panel, .matte-window";
/** The menus: the bar, its popups and the phone's button for them. */
const MENUS = ".menubar, .menu, [role=menu], .menu-sheet-toggle";

const FOCUSABLE = [
  "a[href]",
  "button:not([disabled])",
  "input:not([disabled]):not([type=hidden])",
  "select:not([disabled])",
  "textarea:not([disabled])",
  "[tabindex]:not([tabindex='-1'])",
  "[contenteditable=true]",
  // A submenu's row in the phone's drawer: left out, Tab from one was
  // taken for a Tab from outside and sent back to the top.
  "details > summary",
].join(", ");

/** What can take the focus inside `root`, in Tab order as far as the
 * page's own order goes (nothing here sets a positive tabindex). */
export function focusables(root: Element): HTMLElement[] {
  return [...root.querySelectorAll<HTMLElement>(FOCUSABLE)].filter(
    (el) =>
      el.tabIndex >= 0 &&
      !el.closest("[aria-hidden=true], [inert]") &&
      el.getClientRects().length > 0 &&
      !shutAway(el),
  );
}

/** Whether `el` is inside a submenu (`<details>`) that is shut — its own
 * row, the `<summary>`, aside. Such rows still have boxes to the
 * browser, and cannot take the focus. */
export function shutAway(el: Element): boolean {
  let d = (el.tagName === "SUMMARY" ? el.parentElement?.parentElement : el)?.closest("details");
  while (d) {
    if (!(d as HTMLDetailsElement).open) return true;
    d = d.parentElement?.closest("details") ?? null;
  }
  return false;
}

/** The field a window should open on: its first that takes typing or a
 * choice, else whatever comes first — a window of buttons opens on its
 * first button, which for every window here is never the one that goes
 * ahead. */
function firstStop(win: Element): HTMLElement | null {
  const all = focusables(win);
  return (
    // One that says it goes ahead of a field: the tab of the page a window
    // was opened on.
    all.find((el) => el.dataset.firstStop === "ahead") ??
    all.find(
      (el) =>
        el instanceof HTMLSelectElement ||
        el instanceof HTMLTextAreaElement ||
        (el instanceof HTMLInputElement && el.type !== "checkbox" && el.type !== "radio"),
    ) ??
    // A window opened on one of its pages (Edit › Toolbar… opens
    // Preferences on Tools) starts on that page's tab, not the rail's
    // first, which Enter then switched to.
    all.find((el) => el.dataset.firstStop !== undefined) ??
    // A window of buttons opens on its first button, as said, and not on
    // a tick box before it ("Don't ask again", ticked by the next Space).
    all.find((el) => el instanceof HTMLButtonElement) ??
    all[0] ??
    null
  );
}

/** Whether the main pointer is a finger. */
const coarse = () => typeof matchMedia === "function" && matchMedia("(pointer: coarse)").matches;

let watching = false;

export function watchWindowFocus(doc: Document = document): void {
  if (watching || typeof MutationObserver === "undefined") return;
  watching = true;
  // What had the focus last outside every window: where a window gives
  // it back.
  let returnTo: HTMLElement | null = null;
  // A window's answering buttons stay at its foot as it scrolls; what
  // the focus lands on is kept clear of them. The browser brings a field
  // to the scroller's foot, under the buttons: at twice the size the
  // Export window opened with its first field hidden behind Export, and
  // Tab went on under them.
  const clearOfButtons = (el: HTMLElement) => {
    const win = el.closest(MODAL);
    const buttons = win?.querySelector(".modal-actions");
    // The window itself has the focus on a touch screen, and what holds the
    // buttons reaches below them by its nature: the develop window opened
    // scrolled down, and scrolled again under every tap on the picture, so
    // Pick grey read another place than the one tapped.
    if (!win || !(buttons instanceof HTMLElement) || buttons.contains(el) || el.contains(buttons)) return;
    if (getComputedStyle(buttons).position !== "sticky") return;
    let scroller = buttons.parentElement;
    while (scroller && scroller !== win.parentElement && scroller.scrollHeight <= scroller.clientHeight) {
      scroller = scroller.parentElement;
    }
    if (!scroller || scroller.scrollHeight <= scroller.clientHeight) return;
    const over = el.getBoundingClientRect().bottom - buttons.getBoundingClientRect().top;
    if (over > 0) scroller.scrollTop += over + 8;
  };
  // And kept clear as the window changes size under it (a page zoomed
  // in with the window open).
  doc.defaultView?.addEventListener("resize", () => {
    const el = doc.activeElement;
    if (el instanceof HTMLElement && el.closest(MODAL)) clearOfButtons(el);
  });
  // Tab does not stop where the layers sheet covers: on a narrow window
  // it lies over the tool rail, and Tab from its button walked twenty
  // four tools nobody could see — Enter on one changed the tool unseen.
  let backwards = false;
  let tabbedAt = -Infinity;
  // While a pointer is down nothing is moved from under it: what it
  // pressed was seen, and a grading wheel slid away mid-press.
  // (A finger's press gives the focus just after it has lifted.)
  // Only what the press itself lands on: a window opened by a click takes
  // the focus as the press ends, on a field that may lie under its buttons.
  let pressedTill = -Infinity;
  let pressed: Element | null = null;
  doc.addEventListener(
    "pointerdown",
    (e) => {
      pressedTill = Infinity;
      pressed = e.target instanceof Element ? e.target : null;
    },
    true,
  );
  const underPress = (el: HTMLElement, at: number) =>
    at <= pressedTill && !!pressed && (el.contains(pressed) || !!pressed.closest("label")?.contains(el));
  for (const over of ["pointerup", "pointercancel", "dragend"]) {
    doc.addEventListener(over, (e) => (pressedTill = e.timeStamp + 400), true);
  }
  doc.addEventListener(
    "keydown",
    (e) => {
      if (e.key !== "Tab") return;
      backwards = e.shiftKey;
      tabbedAt = e.timeStamp;
    },
    true,
  );
  // By how much of what can be seen of it the sheet hides, not by its
  // middle: a tool on a rail scrolled sideways had its middle past the
  // window's edge, outside the sheet, and Tab stopped on it unseen. One
  // wholly out of the window counts as covered where the sheet lies
  // over the edge it is past.
  const covered = (el: HTMLElement, sheet: Element) => {
    if (sheet.contains(el)) return false;
    const b = el.getBoundingClientRect();
    const s = sheet.getBoundingClientRect();
    const [w, h] = [window.innerWidth, window.innerHeight];
    const seenW = Math.max(0, Math.min(b.right, w) - Math.max(b.left, 0));
    const seenH = Math.max(0, Math.min(b.bottom, h) - Math.max(b.top, 0));
    if (seenW * seenH <= 0) {
      return b.left < s.right && b.right > s.left && b.top < s.bottom && b.bottom > s.top;
    }
    const hidW = Math.max(0, Math.min(b.right, s.right, w) - Math.max(b.left, s.left, 0));
    const hidH = Math.max(0, Math.min(b.bottom, s.bottom, h) - Math.max(b.top, s.top, 0));
    return hidW * hidH >= (seenW * seenH) / 2;
  };
  const pastTheSheet = (el: HTMLElement) => {
    const sheet = doc.querySelector(".panel.overlay:not([hidden])");
    if (!sheet || el.closest(`${MODAL}, ${MENUS}`) || !covered(el, sheet)) return;
    const stops = focusables(doc.body).filter((s) => !s.closest(MODAL));
    const at = stops.indexOf(el);
    if (at < 0) return;
    for (let i = 1; i < stops.length; i++) {
      const next = stops[(at + (backwards ? -i : i) + stops.length) % stops.length];
      if (!covered(next, sheet)) {
        next.focus();
        return;
      }
    }
  };
  doc.addEventListener(
    "focusin",
    (e) => {
      const el = e.target;
      if (el instanceof HTMLElement && e.timeStamp - tabbedAt < 300) pastTheSheet(el);
      if (el instanceof HTMLElement && el.closest(MODAL) && !underPress(el, e.timeStamp)) {
        clearOfButtons(el);
        doc.defaultView?.requestAnimationFrame(() => {
          if (doc.activeElement === el) clearOfButtons(el);
        });
      }
      if (!(el instanceof HTMLElement) || el.closest(`${MODAL}, ${PANEL}`)) return;
      // Focus that got out of a modal window some way Tab's own round
      // does not cover (a group of radios, a click on the scrim's edge)
      // is put back in it.
      const modals = doc.querySelectorAll(MODAL);
      const top = modals[modals.length - 1];
      if (top) {
        enter(top);
        return;
      }
      // The menus are a way to a window, not a place to come back to:
      // a window opened from a row goes back to where the keyboard (or
      // the pointer) was before the menus — a layer's row, a field, or
      // nothing in particular, where the editor's keys are. Given back
      // to the menu's label, the arrows walked the bar rather than
      // nudging the layer, and Escape let go of it.
      if (el.closest(MENUS)) return;
      returnTo = el;
    },
    true,
  );
  // Focus let go of to the page itself (a press on the canvas) is
  // somewhere too: nothing in particular.
  doc.addEventListener(
    "focusout",
    (e) => {
      const el = e.target;
      if (e.relatedTarget !== null || !(el instanceof HTMLElement)) return;
      if (el.closest(`${MODAL}, ${PANEL}, ${MENUS}`)) return;
      returnTo = null;
    },
    true,
  );
  // On a touch screen a field given the focus brings the keyboard up
  // over half the window before anything is asked of it, so there the
  // window itself takes the focus and Tab begins inside it — whichever
  // way the focus comes to it: a window opened from the phone's drawer
  // was entered by the put-back above, as the drawer gave the focus to
  // its button, and that went to the first field.
  const enter = (win: Element) => {
    if (coarse() && win instanceof HTMLElement) {
      if (!win.hasAttribute("tabindex")) win.setAttribute("tabindex", "-1");
      win.focus({ preventScroll: true });
    } else {
      const first = firstStop(win);
      first?.focus({ preventScroll: true });
      // What it holds is picked, as coming to it by Tab picks it: 500
      // typed into New document's width made 1024500 of it.
      if (first instanceof HTMLInputElement && /^(number|text|search)$/.test(first.type)) first.select();
      // Brought into sight within the window, not the page: at twice the
      // size the Export window opened with the focus four hundred pixels
      // below what showed of it, and nothing said where it was.
      if (first instanceof HTMLElement && typeof first.scrollIntoView === "function") {
        const box = first.getBoundingClientRect();
        const room = doc.defaultView?.innerHeight ?? Infinity;
        if (box.bottom > room || box.top < 0) first.scrollIntoView({ block: "nearest" });
      }
    }
  };
  const open = new Map<Element, HTMLElement | null>();
  const settle = () => {
    const now = new Set<Element>(doc.querySelectorAll(`${MODAL}, ${PANEL}`));
    for (const [win, back] of open) {
      if (now.has(win)) continue;
      open.delete(win);
      // Given back only if nothing else has taken it meanwhile — another
      // window opening from this one has it, and keeps it.
      const lost = doc.activeElement === null || doc.activeElement === doc.body;
      if (lost && back?.isConnected) back.focus({ preventScroll: true });
    }
    for (const win of now) {
      if (open.has(win)) continue;
      open.set(win, returnTo);
      if (win.matches(MODAL)) win.setAttribute("aria-modal", "true");
      if (win.contains(doc.activeElement)) continue;
      // The phone's drawer opened while the canvas's typing box has the
      // caret leaves it there, so Edit's rows act on the words picked in
      // it: entered, the box closed, and Cut took the whole text layer.
      const typing = doc.activeElement;
      if (win.matches(".menu-sheet") && typing instanceof HTMLElement && typing.classList.contains("inline-text")) continue;
      enter(win);
    }
  };
  new MutationObserver(settle).observe(doc.body, { childList: true, subtree: true });
  settle();
  // Round and round inside the window on top.
  doc.addEventListener(
    "keydown",
    (e) => {
      if (e.key !== "Tab" || e.defaultPrevented) return;
      const modals = doc.querySelectorAll(MODAL);
      const top = modals[modals.length - 1];
      if (!top) return;
      const stops = focusables(top);
      if (stops.length === 0) {
        e.preventDefault();
        return;
      }
      const at = stops.indexOf(doc.activeElement as HTMLElement);
      const first = stops[0];
      const last = stops[stops.length - 1];
      if (at === -1) {
        e.preventDefault();
        (e.shiftKey ? last : first).focus();
      } else if (!e.shiftKey && at === stops.length - 1) {
        e.preventDefault();
        first.focus();
      } else if (e.shiftKey && at === 0) {
        e.preventDefault();
        last.focus();
      }
    },
    true,
  );
}

/** The layers panel, whose rows and buttons go away under the focus. */
const SIDE = "aside.panel";
/** And a page of Preferences, where a button pressed goes as what it did is
 * done (a lens file forgotten, a download begun): Tab began again from the
 * window's first page each time. And any window, for one lost by a key
 * (the size worked out in Export, the subject model's Download). */
const KEPT_IN = `${SIDE}, .prefs-pane, ${MODAL}`;

let keeping = false;

/** Keeps the keyboard's place in the layers panel when what held it
 * goes: a deleted row, a removed effect or gradient stop, a button that
 * the deletion disabled (Delete selected layer, Ungroup). The focus fell
 * to the page, and the next Tab began again from the top of it. It goes
 * to the nearest part of the panel still there — the picked row if that
 * part holds one, else its first stop. Only while the focus was the
 * panel's when it went (a row's menu counts, as the menu gives it back
 * to the row): a press elsewhere lets go, so a layer deleted from the
 * canvas does not pull the focus over. */
export function keepPanelFocus(doc: Document = document): void {
  if (keeping || typeof MutationObserver === "undefined") return;
  keeping = true;
  let held: HTMLElement | null = null;
  let chain: Element[] = [];
  /** Where the held stop was on screen, for finding the one nearest. */
  let where: [number, number] = [0, 0];
  /** Whether it was last reached by a press, and when one was made. */
  let pressed = false;
  let pressAt = -Infinity;
  doc.addEventListener(
    "pointerdown",
    () => {
      pressAt = performance.now();
      pressed = true;
    },
    true,
  );
  const inMenu = (el: Element) => !!el.closest("[role=menu]");
  doc.addEventListener(
    "focusin",
    (e) => {
      const el = e.target;
      if (!(el instanceof HTMLElement)) return;
      const panel = el.closest(KEPT_IN);
      // Only a button or a row is kept after: a field the panel took away
      // as it showed another layer was being typed into, not pressed, and
      // a button the focus was handed to then took Space from the hand.
      const field =
        el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement || el instanceof HTMLSelectElement || el.isContentEditable;
      if (panel && field) {
        held = null;
      } else if (panel) {
        held = el;
        pressed = performance.now() - pressAt <= 300;
        const r = el.getBoundingClientRect();
        where = [r.left + r.width / 2, r.top + r.height / 2];
        chain = [];
        for (let a = el.parentElement; a && a !== panel.parentElement; a = a.parentElement) chain.push(a);
        // The panel itself last, whatever the depth: a button sitting
        // straight in it (the align bar's) had the whole panel as its
        // second-nearest part, and the history's "As it began" won.
      } else if (!inMenu(el)) {
        held = null;
      }
    },
    true,
  );
  doc.addEventListener(
    "pointerdown",
    (e) => {
      const el = e.target;
      if (el instanceof Element && (el.closest(KEPT_IN) || inMenu(el))) return;
      held = null;
    },
    true,
  );
  let pending = false;
  const check = () => {
    pending = false;
    const lost = held;
    if (!lost) return;
    const gone = !lost.isConnected || (lost as HTMLButtonElement).disabled === true;
    if (!gone) return;
    const inWindow = chain.some((part) => part.matches(MODAL)) && !chain.some((part) => part.matches(".prefs-pane"));
    if (inWindow && pressed) return;
    // Still on the disabled button (the browser lets go of it only when
    // it next draws), or already fallen to the page.
    const active = doc.activeElement;
    if (active && active !== doc.body && active !== lost) return;
    // Near the lost stop first (what it sat in, and that one's own
    // part), then the layer list — a deleted layer's button or a removed
    // effect's left the focus on the comps' "+" or the proportion lock,
    // where the next Enter or Space did something nobody asked for —
    // and only then the panel's wider parts.
    const list = chain.some((part) => part.matches(SIDE))
      ? doc.querySelector<HTMLElement>(`${SIDE} .layer-list`)
      : null;
    const near = chain.slice(0, 2).filter((part) => !part.matches(KEPT_IN));
    const wider = chain.slice(near.length).filter((part) => !near.includes(part));
    const parts = [...near, ...(list ? [list] : []), ...wider];
    for (const part of parts) {
      if (!part.isConnected) continue;
      // A button or a row, never a field: put in X, the next Delete was
      // typed there rather than taking the layer away. Nor a step of the
      // history or the comps' "+", where the next Enter or Space put
      // the page back to its start or kept a comp nobody asked for.
      // A palette's chips are passed over unless the lost stop was one
      // of that palette's own (a style forgotten goes to the next style).
      // In the layer list, a row and not its eye or lock: Escape and then
      // Enter there hid or locked a layer.
      const ownPalette = chain.find((p) => p.matches(".palette")) ?? null;
      const stops = focusables(part).filter(
        (el) =>
          !(el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement || el instanceof HTMLSelectElement) &&
          !el.isContentEditable &&
          !el.closest(".history") &&
          (!el.closest(".palette") || el.closest(".palette") === ownPalette) &&
          !(part === list && /^(Show|Hide|Lock|Unlock) layer/.test(el.getAttribute("aria-label") ?? "")),
      );
      if (stops.length === 0) {
        // The last layer gone: the list holds the place, empty, rather
        // than handing it on to the panel's wider parts.
        if (part === list && list.isConnected) {
          if (!list.hasAttribute("tabindex")) list.setAttribute("tabindex", "-1");
          list.focus({ preventScroll: true });
          return;
        }
        continue;
      }
      // The picked row if this part holds one, else the stop nearest
      // where the lost one was — the next effect's or stop's, the row
      // that took the deleted one's place — rather than the part's
      // first, which for the panel's properties was a tick box far
      // above the list the focus had been in.
      // (Not where a row only walked to was taken away: the picked one may
      // be twenty rows off and out of sight, and the next Delete took it.)
      const walked = lost.matches("li[data-id]") && !lost.closest(".selected, [aria-selected=true]");
      const picked = walked ? undefined : stops.find((s) => s.closest(".selected, [aria-selected=true]"));
      const far = (s: HTMLElement) => {
        const r = s.getBoundingClientRect();
        return Math.abs(r.top + r.height / 2 - where[1]) * 4 + Math.abs(r.left + r.width / 2 - where[0]);
      };
      const nearest = stops.reduce((a, b) => (far(b) < far(a) ? b : a));
      // In a window, what it is there to do: handed to the button beside it,
      // Enter after "Work out the size" was Cancel's, and nothing was written.
      const next = picked ?? (inWindow ? stops.find((s) => s.matches(".primary")) : undefined) ?? nearest;
      // A row is the keyboard's (`dataset.keys`) if what was lost was:
      // handed on from one pressed with the pointer, the next Delete is
      // nobody's, where it took the layer beside the one deleted.
      if (next.matches("li[data-id]")) {
        next.dataset.keys = (lost.matches("li[data-id]") ? lost.dataset.keys === "1" : !pressed) ? "1" : "";
      }
      next.focus({ preventScroll: true });
      return;
    }
  };
  const later = () => {
    if (pending) return;
    pending = true;
    requestAnimationFrame(check);
  };
  new MutationObserver(later).observe(doc.body, {
    childList: true,
    subtree: true,
    attributes: true,
    attributeFilter: ["disabled"],
  });
}
