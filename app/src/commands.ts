/** The commands that answer to a key, and the keys they answer to.
 *
 * The tools' keys became the person's on the Tools page; these are the
 * other half — save, group, copy a look, send to the back — and they
 * were literals spread through two keydown handlers and a hint string
 * spelled again on every menu row. One table now, read by the handlers,
 * by the menus and by the window that rebinds them, so a key changed in
 * one place is changed everywhere it is written down.
 *
 * A chord is a string: the modifiers in a fixed order and then the key,
 * joined by `+`. `mod` is control or command, whichever the machine
 * has. Brackets are named by what is printed on them rather than by
 * what shift does to them, since the two differ by keyboard.
 */

/** Everything that can be rebound. */
export const COMMANDS = [
  { id: "new", label: "New document", group: "File", chord: "mod+n", typing: true },
  { id: "open", label: "Open…", group: "File", chord: "mod+o", typing: true },
  { id: "save", label: "Save", group: "File", chord: "mod+s", typing: true },
  // Only in the desktop shell, where a document has somewhere to be.
  { id: "save-as", label: "Save as…", group: "File", chord: "mod+shift+s", typing: true },
  { id: "export", label: "Quick export as PNG", group: "File", chord: "mod+alt+shift+s", typing: true },
  { id: "export-window", label: "Export…", group: "File", chord: "mod+shift+e", typing: true },
  { id: "print", label: "Print…", group: "File", chord: "mod+p", typing: true },
  { id: "preferences", label: "Preferences", group: "File", chord: "mod+,", typing: true },
  { id: "undo", label: "Undo", group: "Edit", chord: "mod+z" },
  { id: "redo", label: "Redo", group: "Edit", chord: "mod+shift+z" },
  { id: "cut", label: "Cut", group: "Edit", chord: "mod+x" },
  { id: "copy", label: "Copy", group: "Edit", chord: "mod+c" },
  { id: "paste", label: "Paste", group: "Edit", chord: "mod+v" },
  { id: "paste-in-place", label: "Paste in place", group: "Edit", chord: "mod+shift+v" },
  // Fires while a field has the caret, as it always has. So do the
  // file chords above, which mean nothing to a field: Ctrl+S typed
  // into the zoom box reached the browser's own "save page".
  // Ctrl+J, as Photoshop and Affinity have it: Ctrl+D is Deselect.
  { id: "duplicate", label: "Duplicate", group: "Edit", chord: "mod+j", typing: true },
  { id: "copy-style", label: "Copy style", group: "Edit", chord: "mod+alt+c" },
  { id: "paste-style", label: "Paste style", group: "Edit", chord: "mod+alt+v" },
  { id: "find-replace", label: "Find and replace…", group: "Edit", chord: "mod+f" },
  { id: "select-all", label: "Select all", group: "Select", chord: "mod+a" },
  // These two as well, which a field has no use for: Ctrl+D typed into
  // the bar's Grow box let the region be and opened "Bookmark this page".
  { id: "deselect", label: "Deselect", group: "Select", chord: "mod+d", typing: true },
  { id: "pick-inverse", label: "Inverse", group: "Select", chord: "mod+shift+i", typing: true },
  { id: "group", label: "Group", group: "Layer", chord: "mod+g" },
  { id: "ungroup", label: "Ungroup", group: "Layer", chord: "mod+shift+g" },
  // Ctrl+E, as Photoshop and Affinity have it; it was the quick export.
  { id: "merge-down", label: "Merge down", group: "Layer", chord: "mod+e" },
  { id: "clip", label: "Clip to layer below", group: "Layer", chord: "mod+alt+g" },
  { id: "to-front", label: "Bring to front", group: "Layer", chord: "mod+shift+]" },
  { id: "to-back", label: "Send to back", group: "Layer", chord: "mod+shift+[" },
  // One step at a time, as Photoshop, Illustrator and Figma all have it.
  { id: "forward", label: "Bring forward", group: "Layer", chord: "mod+]" },
  { id: "backward", label: "Send backward", group: "Layer", chord: "mod+[" },
  { id: "zoom-in", label: "Zoom in", group: "View", chord: "mod+=" },
  { id: "zoom-out", label: "Zoom out", group: "View", chord: "mod+-" },
  { id: "zoom-fit", label: "Fit on screen", group: "View", chord: "mod+0" },
  { id: "zoom-actual", label: "Actual size", group: "View", chord: "mod+1" },
  { id: "keys-sheet", label: "Keys and gestures", group: "Help", chord: "shift+/" },
] as const;

export type CommandId = (typeof COMMANDS)[number]["id"];

/** Chords a browser keeps for itself — a new window, a new tab, closing
 * one — and never passes on to a page, whatever it asks. Bound all the
 * same (the desktop shell hears them); a tab just cannot promise them.
 * Ctrl+O is not among them: a page that asks for it gets it. */
const BROWSER_KEEPS = new Set(["mod+n", "mod+shift+n", "mod+t", "mod+shift+t", "mod+w", "mod+shift+w"]);
export const browserKeeps = (chord: string | undefined): boolean => !!chord && BROWSER_KEEPS.has(chord);
export type CommandGroup = (typeof COMMANDS)[number]["group"];

export const COMMAND_GROUPS: readonly CommandGroup[] = ["File", "Edit", "Select", "Layer", "View", "Help"];

/** A person's rebindings: the chord each named command answers to
 * instead of the one it shipped with. An empty string is a command
 * given no chord at all — asked for, not a chord that failed to read. */
export type CommandKeys = Partial<Record<CommandId, string>>;

/** The chords a person has given to menu rows that ship with none:
 * any row of any menu, by the row's id — the same id the desktop's
 * system menu answers with, so it outlives the render that wrote it. */
export type MenuKeys = Record<string, string>;

/** The chords menu rows ship with: the ones a hand from Photoshop presses
 * on its first day. Under everything a person has given anything else, and
 * a row's own is taken off it by giving it none (""). In a box of words the
 * letters are the words' own (bold, italic, underline). */
export const ROW_CHORDS: Readonly<MenuKeys> = {
  "Adjustment-levels": "mod+l",
  "Adjustment-curves": "mod+m",
  "Adjustment-hue-saturation": "mod+u",
  "Adjustment-colour-balance": "mod+b",
  "Adjustment-invert": "mod+i",
  "Adjustment-black-and-white": "mod+shift+u",
  "scale-page": "mod+alt+i",
  // Photoshop's own.
  "select-and-mask": "mod+alt+r",
  guides: "mod+;",
  "hide-panels": "mod+\\",
  // Only where the row is: the shell's own title bar on Windows and Linux.
  // A Mac has it from the system's menu.
  quit: "mod+q",
};

/** Whether a chord may be given to a command or a menu row. A letter
 * or a digit pressed alone is a tool's — the Tools page hands those
 * out — and with only shift it walks a tool's family; a bracket alone
 * sizes the brush. Anything else is free to take. */
export function claimable(chord: string): boolean {
  if (!isChord(chord)) return false;
  const parts = chord.split("+");
  const key = parts.pop()!;
  if (parts.includes("mod") || parts.includes("alt")) return true;
  // Space alone is the hand: held, it pans, and a command given it took
  // the pan away (and showed as a key cap with nothing on it).
  if (key === " ") return false;
  return !/^[a-z0-9[\]]$/.test(key);
}

/** Whether a chord is a character typed: no Ctrl, ⌘ or Alt with it. Such
 * a chord is the command's only away from a field — in a text box a
 * minus given to Duplicate duplicated the layer and the minus was lost,
 * and one given to Undo undid the typing under way. */
export function typesAlone(chord: string): boolean {
  const parts = chord.split("+");
  parts.pop();
  return !parts.includes("mod") && !parts.includes("alt");
}

const isCommandId = (s: unknown): s is CommandId =>
  typeof s === "string" && COMMANDS.some((c) => c.id === s);

/** Whether a string is a chord this can match and show. One key, the
 * modifiers in order, nothing else. */
export function isChord(s: unknown): s is string {
  if (typeof s !== "string") return false;
  const parts = s.split("+");
  const key = parts.pop();
  if (!key || key.length !== 1) return false;
  const seen = new Set<string>();
  for (const p of parts) {
    if (!["mod", "alt", "shift"].includes(p) || seen.has(p)) return false;
    seen.add(p);
  }
  // Space alone (or with shift) is the hand's, whatever a person's older
  // settings gave it: kept, it panned and ran the command both.
  if (key === " " && !seen.has("mod") && !seen.has("alt")) return false;
  // In the order they are written, so one chord is one string.
  return parts.join("+") === ["mod", "alt", "shift"].filter((m) => seen.has(m)).join("+");
}

/** The chord a key press makes, in the same spelling the table uses. */
export function chordFromEvent(e: KeyboardEvent): string {
  // AltGr is a letter being typed (ę, @, €), though Windows reports it as
  // Ctrl+Alt: read as that chord, a command given Ctrl+Alt+E duplicated
  // the text being typed into and ate the ę.
  if (e.getModifierState?.("AltGraph")) return "";
  // On a Mac the command key is ⌘, and Control is the text box's own —
  // Ctrl+E to the end of the line, Ctrl+N to the next — which ran Quick
  // export and New document from inside a text layer.
  if (onAMac() && e.ctrlKey && !e.metaKey) return "";
  const parts: string[] = [];
  if (e.ctrlKey || e.metaKey) parts.push("mod");
  if (e.altKey) parts.push("alt");
  if (e.shiftKey) parts.push("shift");
  // What is printed on the key, not what shift makes of it: a keyboard
  // that gives `}` for shift+`]` would otherwise be a different chord
  // from one that gives `]`.
  const printed: Record<string, string> = {
    BracketLeft: "[",
    BracketRight: "]",
    Comma: ",",
    Period: ".",
    Slash: "/",
    Semicolon: ";",
    Quote: "'",
    Backslash: "\\",
    Minus: "-",
    Equal: "=",
  };
  // Plus and minus are read by what they print: the zoom keys are where
  // they are on no two layouts (a Swedish keyboard's plus sits where a
  // US one has minus, and zoomed out), and the number pad has its own.
  // Plus is the zoom-in key, which a US keyboard has unshifted as "=".
  const sign =
    e.code === "NumpadAdd" || e.key === "+"
      ? "="
      : e.code === "NumpadSubtract" || e.key === "-"
        ? "-"
        : null;
  // A letter on a keyboard that does not write Latin ones (Cyrillic,
  // Greek) is read by where it is: Ctrl+Я is the key Ctrl+Z is, and on
  // those layouts no chord answered at all.
  // And a digit the same, which a Mac's Option turns into a sign of its
  // own: Cmd+Opt+1 was recorded as Cmd+Opt+¡.
  const latin = /^Key([A-Z])$/.exec(e.code) ?? /^Digit([0-9])$/.exec(e.code);
  // (Arabic has two letters on the key B is.)
  const typed = e.key.length === 1 || (latin && !/[\x20-\x7e]/.test(e.key)) ? e.key.toLowerCase() : "";
  // A digit is the digit on its key, whatever shift or the layout makes
  // of it: French keyboards give "&" for 1 unshifted, so Ctrl+1 did not
  // reach Actual size, and Shift+1 read as "!" was free for a command to
  // take from the tool family it walks.
  const digit = /^Digit([0-9])$/.exec(e.code);
  const letter = digit
    ? digit[1]
    : latin && typed && !/[\x20-\x7e]/.test(typed)
      ? latin[1].toLowerCase()
      : typed;
  // By what the key types before where it is: a letter, or one of the
  // signs a chord is written with. By its place first, the key Dvorak
  // prints S on was a semicolon and Ctrl+S saved nothing, and the one a
  // French keyboard prints ; on opened Preferences. Where it types
  // neither (a Swedish å where a US keyboard has its bracket) its place
  // says which it stands for. With shift the sign is what shift makes of
  // it, which only these three say the same of on every layout.
  const shifted: Record<string, string> = { "{": "[", "}": "]", "?": "/" };
  const signs = Object.values(printed);
  const said = /^[a-z]$/.test(typed)
    ? typed
    : e.shiftKey
      ? digit
        ? undefined
        : shifted[typed]
      : signs.includes(typed) && (!digit || typed === "=")
        ? typed
        : undefined;
  const key = sign ?? said ?? printed[e.code] ?? letter;
  if (!key) return "";
  parts.push(key);
  return parts.join("+");
}

/** A chord as a person reads it. `mod` is written as the machine's own
 * name for it, since that is what is printed on their keyboard. */
export function chordLabel(chord: string, mac = onAMac()): string {
  const parts = chord.split("+");
  const key = parts.pop() ?? "";
  const named: Record<string, string> = { mod: mac ? "Cmd" : "Ctrl", alt: mac ? "Opt" : "Alt", shift: "Shift" };
  // Space is a key with a name, not a blank ("Ctrl+ ").
  return [...parts.map((p) => named[p] ?? p), key === " " ? "Space" : key.toUpperCase()].join("+");
}

/** Words that name Ctrl and Alt, as a Mac's keyboard prints them: ⌘
 * where the editor reads Ctrl as the command key, Option for Alt. On a
 * Mac, "Ctrl-click" said literally is a right-click. */
export function macWords(text: string, mac = onAMac()): string {
  if (!mac) return text;
  return text
    .replace(/\bCtrl\b/g, "Cmd")
    .replace(/\bctrl\b/g, "cmd")
    .replace(/\bAlt\b/g, "Option")
    .replace(/\balt\b/g, "option");
}

export function onAMac(): boolean {
  if (typeof navigator === "undefined") return false;
  return /mac|iphone|ipad/i.test(navigator.platform || navigator.userAgent || "");
}

/** The chords as they stand, a person's rebindings over the defaults:
 * which command each chord fires, and what each command's chord is. A
 * command whose default chord a rebinding took is left with none, and
 * says so with an empty string. */
/** A chord kept before the digit keys were read by the key rather than
 * by what shift made of it: `mod+shift+!` is pressed as `mod+shift+1`
 * now, and kept as it was it could not be pressed at all. Read as the
 * key it was on a US keyboard, where those were made. */
const SHIFTED_DIGITS: Record<string, string> = {
  "!": "1",
  "@": "2",
  "#": "3",
  $: "4",
  "%": "5",
  "^": "6",
  "&": "7",
  "*": "8",
  "(": "9",
  ")": "0",
};
export function asPressed(chord: string): string {
  const parts = chord.split("+");
  const key = parts[parts.length - 1];
  if (!parts.includes("shift") || !(key in SHIFTED_DIGITS)) return chord;
  return [...parts.slice(0, -1), SHIFTED_DIGITS[key]].join("+");
}

export function boundChords(
  rebound: CommandKeys,
  menuKeys: MenuKeys = {},
): {
  byChord: Record<string, CommandId>;
  of: Record<CommandId, string>;
  /** Which menu row each chord a person gave one runs. */
  menuByChord: Record<string, string>;
  /** And the chord of each menu row that has one. */
  menuOf: Record<string, string>;
  /** The chords among those that no person gave (`ROW_CHORDS`). */
  shipped: Set<string>;
} {
  const held = new Map<CommandId, string>();
  for (const c of COMMANDS) held.set(c.id, c.chord);
  for (const [id, chord] of Object.entries(rebound)) {
    if (isCommandId(id) && ((isChord(chord) && claimable(asPressed(chord))) || chord === ""))
      held.set(id, asPressed(chord));
  }
  // Defaults first and rebindings after, so a rebinding takes its chord
  // from whoever held it.
  const order = [...held.keys()].sort((a, b) => Number(a in rebound) - Number(b in rebound));
  const byChord: Record<string, CommandId> = {};
  const of: Partial<Record<CommandId, string>> = {};
  for (const id of order) {
    const chord = held.get(id)!;
    of[id] = chord;
    if (!chord) continue;
    const loser = byChord[chord];
    if (loser) of[loser] = "";
    byChord[chord] = id;
  }
  // A menu row's chord comes last of all: it was given on purpose,
  // over whatever command held it.
  const menuByChord: Record<string, string> = {};
  const menuOf: Record<string, string> = {};
  for (const [row, kept] of Object.entries(menuKeys)) {
    const chord = asPressed(kept);
    if (!claimable(chord)) continue;
    const loser = byChord[chord];
    if (loser) {
      of[loser] = "";
      delete byChord[chord];
    }
    const rowLoser = menuByChord[chord];
    if (rowLoser) delete menuOf[rowLoser];
    menuByChord[chord] = row;
    menuOf[row] = chord;
  }
  const shipped = new Set<string>();
  for (const [row, chord] of Object.entries(ROW_CHORDS)) {
    if (row in menuKeys || byChord[chord] || menuByChord[chord]) continue;
    menuByChord[chord] = row;
    menuOf[row] = chord;
    shipped.add(chord);
  }
  return { byChord, of: of as Record<CommandId, string>, menuByChord, menuOf, shipped };
}

/** Give `chord` to a command or a menu row, as the Keys page does. A
 * chord a command holds changes hands: that command takes the chord
 * the taker had, so a swap leaves nothing unreachable, or is left with
 * none; a menu row holding it swaps with a row, and is left with none
 * when a command takes it. An empty chord takes the target's away. Rebindings
 * that only say a default again are not kept. */
export function giveChord(
  target: { command: CommandId } | { row: string },
  chord: string,
  rebound: CommandKeys,
  menuKeys: MenuKeys,
): { commandKeys: CommandKeys; menuKeys: MenuKeys } {
  const now = boundChords(rebound, menuKeys);
  const commandKeys: CommandKeys = { ...rebound };
  const rows: MenuKeys = { ...menuKeys };
  const had = "command" in target ? now.of[target.command] : (now.menuOf[target.row] ?? "");
  if (chord) {
    const holder = now.byChord[chord];
    const rowHolder = now.menuByChord[chord];
    if (holder && !("command" in target && target.command === holder)) {
      commandKeys[holder] = had && claimable(had) ? had : "";
    }
    // A row swaps with a row; given to a command, it only lets the chord
    // go. Handed the command's own chord, a row not in the menus just
    // then (Copy as image, with nothing picked) took Ctrl+G unseen, and
    // ran where Group was asked for.
    if (rowHolder && !("row" in target && target.row === rowHolder)) {
      if ("row" in target && had && claimable(had)) rows[rowHolder] = had;
      else delete rows[rowHolder];
    }
  }
  if ("command" in target) commandKeys[target.command] = chord;
  else if (chord || target.row in ROW_CHORDS) rows[target.row] = chord;
  else delete rows[target.row];
  for (const id of Object.keys(commandKeys) as CommandId[]) {
    const shipped = COMMANDS.find((c) => c.id === id)?.chord;
    if (commandKeys[id] === shipped) delete commandKeys[id];
  }
  return { commandKeys, menuKeys: rows };
}

/** Put a command back to the chord it shipped with, taking that chord
 * back from whoever holds it now. */
export function restoreChord(
  command: CommandId,
  rebound: CommandKeys,
  menuKeys: MenuKeys,
): { commandKeys: CommandKeys; menuKeys: MenuKeys } {
  // Given back as any chord is given (`giveChord`): whoever holds the
  // shipped chord now takes this command's in exchange. Taken from it
  // without one, it went back to its own shipped chord — which a third
  // command could be holding, and a command was left with no key at all.
  // The holder goes back to its own shipped chord where that is free,
  // which is what a person putting things back expects; only where a
  // third holds that does it keep the one handed over.
  const shipped = COMMANDS.find((c) => c.id === command)!.chord;
  const holder = boundChords(rebound, menuKeys).byChord[shipped];
  const given = giveChord({ command }, shipped, rebound, menuKeys);
  if (!holder || holder === command) return given;
  const own = COMMANDS.find((c) => c.id === holder)?.chord;
  if (!own) return given;
  const after = boundChords(given.commandKeys, given.menuKeys);
  const takenBy = after.byChord[own];
  if ((takenBy && takenBy !== holder) || after.menuByChord[own]) return given;
  const commandKeys = { ...given.commandKeys };
  delete commandKeys[holder];
  return { commandKeys, menuKeys: given.menuKeys };
}

/** Put a menu row back to the chord it shipped with, taking that back from
 * whoever holds it now, or to none. */
export function restoreRow(row: string, rebound: CommandKeys, menuKeys: MenuKeys): { commandKeys: CommandKeys; menuKeys: MenuKeys } {
  const { [row]: _, ...rest } = menuKeys;
  const shipped = ROW_CHORDS[row];
  if (!shipped || boundChords(rebound, rest).menuOf[row] === shipped) return { commandKeys: rebound, menuKeys: rest };
  const given = giveChord({ row }, shipped, rebound, menuKeys);
  // (Its own again where nobody else holds it, not one a person gave.)
  const { [row]: __, ...others } = given.menuKeys;
  return boundChords(given.commandKeys, others).menuOf[row] === shipped ? { ...given, menuKeys: others } : given;
}

/** Whether a command fires while the caret is in a field. */
export const firesWhileTyping = (id: CommandId): boolean =>
  COMMANDS.some((c) => c.id === id && "typing" in c && c.typing);

/** Whether a command runs again while its keys are held. Undo, zooming
 * and moving in the stack go on as a held key asks; the rest run once a
 * press: held past the system's repeat delay, Ctrl+S saved a file at every
 * repeat (seven downloads for one press), Ctrl+G nested thirteen groups,
 * and "?" flashed the keys sheet open and shut fifteen times a second. */
export function repeatsWhileHeld(id: CommandId): boolean {
  return ["undo", "redo", "forward", "backward", "zoom-in", "zoom-out"].includes(id);
}
