/** The questions the app asks and waits on: yes or no, and a name or a
 * number typed.
 *
 * A browser's own `confirm` and `prompt` stop the page until they are
 * answered. The desktop shell's do not: its dialog plugin puts a
 * `confirm` of its own in every page that answers later, with a promise —
 * and a promise is not nothing, so every question was taken as a yes, and
 * a window closed over unsaved work closed. A Mac's web view has no
 * `prompt` at all. So in the shell the question is a window of the app's
 * own, and what waited on it goes on once it is answered. */
import { isTauri } from "./nativeMenu";

/** Questions already answered yes, for the one call that asks again. */
const granted = new Set<string>();

/** Ask, and be told yes or no: at once in a browser, a promise of it in
 * the shell. For what can wait (`await ask(…)`). */
export function ask(message: string): boolean | Promise<boolean> {
  return isTauri() ? inPage(message, null).then((said) => said !== null) : window.confirm(message);
}

/** Ask, from what cannot wait. In the shell the answer now is no, and
 * once it is yes `again` is called — whatever asked, from its top — and is
 * told yes this time. */
export function confirmed(message: string, again: () => void): boolean {
  if (granted.delete(message)) return true;
  const said = ask(message);
  if (typeof said === "boolean") return said;
  void said.then((yes) => {
    if (!yes) return;
    granted.add(message);
    try {
      again();
    } finally {
      granted.delete(message);
    }
  });
  return false;
}

/** Whether `confirmed` is about to say yes to this without asking: what
 * is done before the question has been done. */
export const isGranted = (message: string) => granted.has(message);

/** Ask for a word or a number, `offered` in the box. In the shell the
 * answer now is none, and `again` is handed it once it is typed. */
export function askFor(message: string, offered: string, again: (said: string) => void): string | null {
  if (!isTauri()) return window.prompt(message, offered);
  void inPage(message, offered).then((said) => {
    if (said !== null) again(said);
  });
  return null;
}

/** Whether a question stands. */
export const asking = () => document.querySelector(".ask-scrim") !== null;

/** One at a time: a window closed while a question stands asks after it. */
let last: Promise<unknown> = Promise.resolve();
function inPage(message: string, offered: string | null): Promise<string | null> {
  const next = last.then(() => put(message, offered));
  last = next.catch(() => {});
  return next;
}

function put(message: string, offered: string | null): Promise<string | null> {
  return new Promise((resolve) => {
    const scrim = document.createElement("div");
    scrim.className = "modal-scrim ask-scrim";
    const box = document.createElement("div");
    box.className = "modal ask";
    box.setAttribute("role", "dialog");
    box.setAttribute("aria-modal", "true");
    box.setAttribute("aria-label", message);
    const words = document.createElement("p");
    words.textContent = message;
    box.append(words);
    let field: HTMLInputElement | null = null;
    if (offered !== null) {
      field = document.createElement("input");
      field.type = "text";
      field.value = offered;
      field.setAttribute("aria-label", message);
      box.append(field);
    }
    const row = document.createElement("div");
    row.className = "modal-actions";
    const button = (label: string, kind: string, answer: () => string | null) => {
      const b = document.createElement("button");
      b.type = "button";
      b.className = kind;
      b.textContent = label;
      b.addEventListener("click", () => done(answer()));
      row.append(b);
      return b;
    };
    // Where the keys were, to be given back: they fell to the page, and the
    // window that asked no longer heard Escape.
    const from = document.activeElement;
    const no = button("Cancel", "mask-button", () => null);
    const yes = button("OK", "mask-button primary", () => field?.value ?? "");
    box.append(row);
    scrim.append(box);
    let open = true;
    function done(answer: string | null) {
      if (!open) return;
      open = false;
      scrim.remove();
      if (from instanceof HTMLElement && from.isConnected) from.focus();
      resolve(answer);
    }
    // Its keys are its own: the window under it (a develop window asked
    // whether to be left) would hear Escape as well.
    scrim.addEventListener("keydown", (e) => {
      e.stopPropagation();
      if (e.key === "Escape") done(null);
      else if (e.key === "Enter" && e.repeat) {
        // Held from the press that asked: it answered itself.
        e.preventDefault();
      } else if (e.key === "Enter" && e.target !== no) {
        e.preventDefault();
        yes.click();
      }
    });
    document.body.append(scrim);
    if (field) {
      field.focus();
      field.select();
    } else yes.focus();
  });
}
