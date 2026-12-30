/** Work under way that leaving the page would lose — a raw file being
 * developed after Place, a batch of raws being exported — asks before
 * the page is left, as the develop window asks while it is up. Each
 * hold is let go of when its work is done. */
let held = 0;

if (typeof window !== "undefined") {
  window.addEventListener("beforeunload", (e) => {
    if (held === 0) return;
    e.preventDefault();
    // The older browsers' way of asking.
    e.returnValue = "";
  });
}

/** Whether any such work is under way: the desktop app's window never fires
 * the event above, and asks for itself as it is closed. */
export const workUnderWay = () => held > 0;

/** Ask before the page is left until the returned function is called. */
export function holdTheLeave(): () => void {
  held += 1;
  let let_go = false;
  return () => {
    if (let_go) return;
    let_go = true;
    held -= 1;
  };
}

/** `work`, with the page asking before it is left while it runs. */
export async function whileHeld<T>(work: () => Promise<T>): Promise<T> {
  const release = holdTheLeave();
  try {
    return await work();
  } finally {
    release();
  }
}
