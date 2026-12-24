/**
 * Keys an input method is using are its own.
 *
 * Japanese, Chinese and Korean are typed through a composition: the
 * letters typed become a reading, the reading is turned into the words
 * chosen, and while that is going on Escape takes back the candidate and
 * Enter accepts it. The browser says so on the key (`isComposing`, and
 * Safari's accepting Enter by keyCode 229). The editor's keys knew
 * nothing of it: Escape threw away the whole text block being typed,
 * Enter in Find and replace replaced everything with the unconverted
 * reading, and every window closed on the Escape meant for a candidate.
 *
 * Rather than teach every handler, the keys are stopped here, on the
 * window in its capture phase before anything else hears them, the way
 * `touch.ts` wears modifiers onto pointer events: nothing in the editor
 * sees a key the input method is using. Stopping a key does not stop the
 * browser doing what it does with it, so the composition itself goes on
 * as it would anywhere else.
 */
export function composingKey(e: KeyboardEvent): boolean {
  return e.isComposing || e.keyCode === 229;
}

export function holdKeysWhileComposing(target: Window = window): () => void {
  const hold = (e: KeyboardEvent) => {
    if (composingKey(e)) e.stopImmediatePropagation();
  };
  target.addEventListener("keydown", hold, true);
  target.addEventListener("keyup", hold, true);
  return () => {
    target.removeEventListener("keydown", hold, true);
    target.removeEventListener("keyup", hold, true);
  };
}

/** Pressing something while words are still being composed in a field ends
 * the composition, and the browser brings the field back into sight as it
 * does: scrolled away meanwhile, it took what was under the finger with it
 * between the press and the lift, and the press did nothing. Android's
 * keyboards compose every word. So the field is left here, as the press
 * begins, and what had been scrolled stays where it was. */
export function keepPressWhileComposing(target: Window = window): () => void {
  let composing: Element | null = null;
  const began = (e: Event) => (composing = e.target instanceof Element ? e.target : null);
  const ended = () => (composing = null);
  const pressed = (e: MouseEvent) => {
    const field = composing;
    if (!(field instanceof HTMLElement) || document.activeElement !== field) return;
    if (!(e.target instanceof Element) || field.contains(e.target)) return;
    const box = field.getBoundingClientRect();
    const at: [Element, number, number][] = [];
    let seen = box.bottom > 0 && box.top < target.innerHeight;
    for (let up = field.parentElement; up; up = up.parentElement) {
      const r = up.getBoundingClientRect();
      if (up.scrollHeight > up.clientHeight) seen &&= box.bottom > r.top && box.top < r.bottom;
      at.push([up, up.scrollLeft, up.scrollTop]);
    }
    // In sight, it is brought nowhere.
    if (seen) return;
    const hold = () => {
      for (const [el, x, y] of at) {
        if (el.scrollLeft !== x) el.scrollLeft = x;
        if (el.scrollTop !== y) el.scrollTop = y;
      }
    };
    field.blur();
    hold();
  };
  target.addEventListener("compositionstart", began, true);
  target.addEventListener("compositionend", ended, true);
  target.addEventListener("mousedown", pressed, true);
  return () => {
    target.removeEventListener("compositionstart", began, true);
    target.removeEventListener("compositionend", ended, true);
    target.removeEventListener("mousedown", pressed, true);
  };
}
