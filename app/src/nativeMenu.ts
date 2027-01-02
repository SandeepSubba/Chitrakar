/** The desktop shell's menu bar, built from the same description the
 * in-window bar renders — so the two never drift and a menu is written
 * once. In a browser none of this runs and the in-window bar stays.
 *
 * The items carry no accelerators. Every shortcut the menu names is
 * already handled by the app's own keydown handling, which knows what has
 * focus — a native accelerator would take the key first and fire the
 * canvas action while someone is typing in a text layer.
 */

/** One row of a menu: a separator, or something to pick. */
export type MenuEntry =
  | { kind: "sep" }
  | {
      kind: "item";
      id: string;
      /** The glyph the in-window row draws; a native row has none. */
      icon: string;
      label: string;
      hint?: string;
      /** Greyed out: nothing it could act on now. */
      disabled?: boolean;
      run: () => void;
    }
  | {
      /** A row that opens a menu of its own beside it. What every editor
       * does with a family of eight alignments or four ways to combine
       * shapes: one row on the menu, the family behind it. */
      kind: "sub";
      id: string;
      icon: string;
      label: string;
      entries: MenuEntry[];
    };

/** Whether every row behind a row of rows is greyed out, so that the
 * row itself is: there is nothing in it to choose. */
export const subIsDead = (sub: Extract<MenuEntry, { kind: "sub" }>): boolean =>
  sub.entries.some((e) => e.kind !== "sep") &&
  sub.entries.every((e) => e.kind === "sep" || (e.kind === "item" ? !!e.disabled : subIsDead(e)));

/** One menu on the bar. */
export type MenuSpec = { id: string; label: string; entries: MenuEntry[] };

/** Whether the app is running inside the Tauri shell rather than a
 * browser tab. */
export const isTauri = () =>
  typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

/** What the menu looks like, as a string: rebuilding the native menu on
 * every render would tear it down under the pointer, so the caller only
 * rebuilds when this changes. Labels and hints carry the state that shows
 * — a tick beside the current units, beside Guides while they show —
 * so they are what the signature is made of. */
const entriesSignature = (entries: MenuEntry[]): string =>
  entries
    .map((e) =>
      e.kind === "sep"
        ? "-"
        : e.kind === "sub"
          ? `${e.id}|${e.label}[${entriesSignature(e.entries)}]`
          : `${e.id}|${e.label}|${e.hint ?? ""}|${e.disabled ? 0 : 1}`,
    )
    .join(",");

export const menuSignature = (menus: MenuSpec[]) =>
  menus.map((m) => `${m.label}:${entriesSignature(m.entries)}`).join(";");

/** The row with this id, wherever in the menus it sits. */
export function findEntry(
  entries: MenuEntry[],
  id: string,
): Extract<MenuEntry, { kind: "item" }> | undefined {
  for (const e of entries) {
    if (e.kind === "item" && e.id === id) return e;
    if (e.kind === "sub") {
      const inside = findEntry(e.entries, id);
      if (inside) return inside;
    }
  }
  return undefined;
}

/** Build the menu bar and hand it to the OS. `dispatch` is called with
 * the id of whatever was picked; the caller routes it to a handler that
 * is current, since this menu outlives the render that built it. */
/** Whether the shell is on a phone or a tablet, where there is no
 * system menu bar to hand the menus to: they stay in the window. An
 * iPad asks for desktop pages and calls itself a Mac, so it is told
 * apart by having a touch screen, which no Mac has. */
export const onMobile = () => {
  if (typeof navigator === "undefined") return false;
  const ua = navigator.userAgent || "";
  return /android|iphone|ipad|ipod/i.test(ua) || (/macintosh/i.test(ua) && navigator.maxTouchPoints > 1);
};

export function setNativeMenu(
  menus: MenuSpec[],
  dispatch: (id: string) => void,
  appName: string,
): Promise<void> {
  // One at a time, and of several asked for while one is made only the last:
  // made side by side, an older one could come up over the newer.
  const mine = ++asked;
  const next = making.then(() => (mine === asked ? make(menus, dispatch, appName) : undefined));
  making = next.catch(() => {});
  return next;
}
let asked = 0;
let making: Promise<void> = Promise.resolve();
/** The rows of the menu that is up. The shell keeps each until it is told to
 * let go: some three hundred more at every row greyed, and on Windows sixty
 * menus of the ten thousand a program may have. */
let up: { close(): Promise<void> }[] = [];

async function make(menus: MenuSpec[], dispatch: (id: string) => void, appName: string): Promise<void> {
  if (onMobile()) throw new Error("no system menu bar on a phone or a tablet");
  const api = await import("@tauri-apps/api/menu");
  const made: { close(): Promise<void> }[] = [];
  const kept = async <T extends { close(): Promise<void> }>(row: Promise<T>): Promise<T> => {
    const it = await row;
    made.push(it);
    return it;
  };
  const MenuItem = { new: (o: Parameters<typeof api.MenuItem.new>[0]) => kept(api.MenuItem.new(o)) };
  const PredefinedMenuItem = {
    new: (o: Parameters<typeof api.PredefinedMenuItem.new>[0]) => kept(api.PredefinedMenuItem.new(o)),
  };
  const Submenu = { new: (o: Parameters<typeof api.Submenu.new>[0]) => kept(api.Submenu.new(o)) };
  const mac = /Mac/.test(navigator.platform);

  // One "&" is a menu's own mark, for the letter after it, and is taken
  // off: "Black & white" read "Black  white".
  const said = (label: string) => label.replace(/&/g, "&&");

  const sep = () => PredefinedMenuItem.new({ item: "Separator" });

  // macOS expects the first submenu to be the application's own, and it
  // is where About and Quit live whatever else the app offers.
  const app = await Submenu.new({
    text: appName,
    items: await Promise.all([
      // (What is a Mac's alone is only there: on Windows most did nothing, and
      // Hide hid the window with no way to have it back.)
      ...(mac ? [PredefinedMenuItem.new({ item: { About: null } }), sep()] : []),
      // A Mac looks for its settings here and nowhere else. It is the
      // same row the in-window View menu carries, dispatched by the
      // same id, so there is one handler and not two.
      MenuItem.new({
        id: "prefs",
        text: "Settings…",
        action: () => dispatch("prefs"),
      }),
      sep(),
      ...(mac
        ? [
            PredefinedMenuItem.new({ item: "Services" }),
            sep(),
            PredefinedMenuItem.new({ item: "Hide" }),
            PredefinedMenuItem.new({ item: "HideOthers" }),
            PredefinedMenuItem.new({ item: "ShowAll" }),
            sep(),
          ]
        : []),
      // The window asked to close, as its own button asks it, and not the
      // system's own Quit: that ended the app where it stood, and work not
      // yet saved went with it unasked.
      MenuItem.new({
        id: "quit",
        text: `Quit ${appName}`,
        accelerator: "CmdOrCtrl+Q",
        action: () => {
          void import("@tauri-apps/api/window").then(({ getCurrentWindow }) => getCurrentWindow().close());
        },
      }),
    ]),
  });

  type Row = Awaited<ReturnType<typeof MenuItem.new>> | Awaited<ReturnType<typeof Submenu.new>> | Awaited<ReturnType<typeof sep>>;
  const rows = (entries: MenuEntry[]): Promise<Row[]> =>
    Promise.all(
      entries.map(async (e) =>
        e.kind === "sep"
          ? sep()
          : e.kind === "sub"
            ? Submenu.new({ text: said(e.label), items: await rows(e.entries), enabled: !subIsDead(e) })
            : MenuItem.new({
                id: e.id,
                // The hint is the tick or the note the in-window row
                // puts on its right; a native row has one column, so it
                // rides along in the text.
                text: said(e.hint && e.hint !== "✓" ? `${e.label} (${e.hint})` : e.hint ? `✓ ${e.label}` : e.label),
                enabled: !e.disabled,
                action: () => dispatch(e.id),
              }),
      ),
    );

  // A Mac's text boxes answer Cmd+C, X, V and A only through the menu bar's
  // own rows for them: without these none of the four did anything in a box,
  // and no paste ever reached the page, a picture from another program
  // included. In a row of their own, since the ones above act on layers.
  const inText = mac
    ? [
        await sep(),
        await Submenu.new({
          text: "In a text box",
          items: await Promise.all(
            (["Cut", "Copy", "Paste", "SelectAll"] as const).map((item) => PredefinedMenuItem.new({ item })),
          ),
        }),
      ]
    : [];
  // The Window menu begins with the window itself, minimised and closed the
  // way every other Mac app allows.
  const ofTheWindow = await Promise.all([
    PredefinedMenuItem.new({ item: "Minimize" }),
    PredefinedMenuItem.new({ item: "Maximize" }),
    PredefinedMenuItem.new({ item: "CloseWindow" }),
    sep(),
  ]);
  const submenus = await Promise.all(
    menus.map(async (m) =>
      Submenu.new({
        text: said(m.label),
        items: [
          ...(m.id === "window" ? ofTheWindow : []),
          ...(await rows(m.entries)),
          ...(m.id === "edit" ? inText : []),
        ],
      }),
    ),
  );

  const menu = await kept(api.Menu.new({ items: [app, ...submenus] }));
  const before = await menu.setAsAppMenu();
  const old = before ? [...up, before] : up;
  up = made;
  await Promise.all(old.map((row) => row.close().catch(() => {})));
}
