/** Who draws the top of the window.
 *
 * On a Mac the menus belong on the system's own bar and the window keeps
 * its title bar. On Windows and Linux the shell's window has neither: the
 * page draws one bar with the menus, the document's name and the window's
 * buttons on it, as Photoshop and Affinity have there. The window is made
 * without the system's bar in `tauri.windows.conf.json` and
 * `tauri.linux.conf.json`. In a browser the tab is the window's business,
 * and an installed app on a desktop may hand the page its title bar
 * (`window-controls-overlay` in the manifest), which the stylesheet sees to.
 */

import { isTauri, onMobile } from "./nativeMenu";

const mac = () => typeof navigator !== "undefined" && /Mac/.test(navigator.platform);

/** Whether the menus go to the system's menu bar. */
export const menusOnTheSystem = (): boolean => isTauri() && !onMobile() && mac();

/** Whether the page draws the window's title bar, buttons and all. */
export const drawsTitleBar = (): boolean => isTauri() && !onMobile() && !mac();

/** Have the window do what one of its buttons does. Close asks first where
 * there is work to lose, as the system's own button would have it. */
export async function windowDo(what: "minimize" | "toggleMaximize" | "close"): Promise<void> {
  try {
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    await getCurrentWindow()[what]();
  } catch (err) {
    console.warn(`the window would not ${what}:`, err);
  }
}

/** Say whether the window fills the screen, now and as that changes. Gives
 * back what stops it. */
export function watchMaximized(say: (is: boolean) => void): () => void {
  let left = false;
  let stop: (() => void) | undefined;
  void (async () => {
    const { getCurrentWindow } = await import("@tauri-apps/api/window");
    const w = getCurrentWindow();
    const ask = async () => {
      const is = await w.isMaximized();
      if (!left) say(is === true);
    };
    const un = await w.onResized(() => void ask().catch(() => {}));
    if (left) un();
    else stop = un;
    await ask();
  })().catch(() => {});
  return () => {
    left = true;
    stop?.();
  };
}
