/**
 * Enter and Escape are pressed once, however long they are held.
 *
 * A key held past the system's repeat delay is pressed again some thirty
 * times a second, and a browser presses a focused button at each: Enter
 * held a moment on Save wrote the file a dozen times, and on a menu row
 * opened its window and went on to answer it, unseen. Escape held closed a
 * window and then let go of what was picked behind it. Someone slow to lift
 * a finger meets it at every press. So the repeats are stopped here, before
 * anything hears them — but for Enter in writing of several lines, begun
 * there, where a held key is more lines.
 */
export function onePressOfHeldKeys(target: Window = window): () => void {
  let begun: EventTarget | null = null;
  const pressed = (e: KeyboardEvent) => {
    if (e.key !== "Enter" && e.key !== "Escape") return;
    if (!e.repeat) {
      begun = e.target;
      return;
    }
    const lines =
      e.key === "Enter" &&
      e.target === begun &&
      (e.target instanceof HTMLTextAreaElement || (e.target instanceof HTMLElement && e.target.isContentEditable));
    if (lines) return;
    e.preventDefault();
    e.stopImmediatePropagation();
  };
  target.addEventListener("keydown", pressed, true);
  return () => target.removeEventListener("keydown", pressed, true);
}
