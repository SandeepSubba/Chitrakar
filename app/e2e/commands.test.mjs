// Unit tests for `src/commands.ts` — which chord runs which command or
// menu row, and how a chord changes hands when it is given away. Asked
// without a browser.
//
//   node e2e/commands.test.mjs
import { build } from "esbuild";
import { unlinkSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const tmp = join(here, "out", "commands.generated.mjs");
await build({
  entryPoints: [join(here, "..", "src", "commands.ts")],
  bundle: true,
  format: "esm",
  outfile: tmp,
  logLevel: "silent",
});
const { COMMANDS, boundChords, chordFromEvent, claimable, giveChord, repeatsWhileHeld, restoreChord, restoreRow, typesAlone } = await import("file://" + tmp);
unlinkSync(tmp);

let ran = 0;
const fails = [];
const check = (cond, msg) => {
  ran += 1;
  if (!cond) fails.push(msg);
};

// AltGr is typing, though Windows reports it as Ctrl+Alt: it makes no
// chord, so a command given Ctrl+Alt+E does not eat a typed ę.
const keyEvent = (key, code, altGraph) => ({
  key,
  code,
  ctrlKey: true,
  metaKey: false,
  altKey: true,
  shiftKey: false,
  getModifierState: (m) => m === "AltGraph" && altGraph,
});
check(chordFromEvent(keyEvent("ę", "KeyE", true)) === "", "AltGr+E is a letter, not a chord");
check(chordFromEvent(keyEvent("e", "KeyE", false)) === "mod+alt+e", "Ctrl+Alt+E is still a chord");
check(chordFromEvent(keyEvent("¡", "Digit1", false)) === "mod+alt+1", "Cmd+Opt+1 on a Mac is the digit, not ¡");
// A digit is the digit on its key: a French keyboard's unshifted 1 is
// "&", and Ctrl+1 did not reach Actual size; Shift+1 read as "!" could be
// given to a command, which took it from a tool family's walk.
const press = (key, code, mods) => ({ key, code, ctrlKey: false, metaKey: false, altKey: false, shiftKey: false, getModifierState: () => false, ...mods });
check(chordFromEvent(press("&", "Digit1", { ctrlKey: true })) === "mod+1", "Ctrl+1 on AZERTY is Ctrl+1");
check(chordFromEvent(press("!", "Digit1", { shiftKey: true })) === "shift+1", "Shift+1 is shift and the digit");
check(!claimable("shift+1"), "and is a tool family's, not a command's");
check(chordFromEvent(press("-", "Digit6", {})) === "-", "AZERTY's minus is still minus");
// On a Mac, Control is the text box's (Ctrl+E to the line's end), not ⌘.
const realNavigator = Object.getOwnPropertyDescriptor(globalThis, "navigator");
Object.defineProperty(globalThis, "navigator", { value: { platform: "MacIntel" }, configurable: true });
check(chordFromEvent(press("e", "KeyE", { ctrlKey: true })) === "", "Ctrl+E on a Mac is no chord");
check(chordFromEvent(press("e", "KeyE", { metaKey: true })) === "mod+e", "Cmd+E on a Mac is");
if (realNavigator) Object.defineProperty(globalThis, "navigator", realNavigator);
else delete globalThis.navigator;

// What may be given: a letter alone is a tool's, with shift a tool
// family's, a bracket alone the brush's; with ctrl or alt anything is.
check(!claimable("k"), "a letter alone is a tool's");
check(!claimable(" "), "Space alone is the hand's");
check(
  boundChords({ duplicate: " " }, {}).of.duplicate !== " ",
  "and a Space kept from before is not a chord read back",
);
check(claimable("-") && typesAlone("-") && typesAlone("shift+/"), "a sign alone may be taken, and is a character typed");
check(!typesAlone("mod+-") && !typesAlone("alt+shift+x"), "with Ctrl or Alt it is not");
check(!claimable("shift+k"), "shift and a letter walk a tool family");
check(!claimable("]"), "a bracket alone sizes the brush");
check(claimable("mod+k") && claimable("alt+k") && claimable("mod+alt+shift+7"), "with ctrl or alt, anything");
check(claimable("shift+/") && claimable("/"), "punctuation alone is free");
check(!claimable("shift+mod+k"), "modifiers out of order are not a chord");

// Every command has a chord nobody else ships with.
{
  const b = boundChords({});
  const chords = COMMANDS.map((c) => c.chord);
  check(new Set(chords).size === chords.length, "no two commands ship with one chord");
  check(COMMANDS.every((c) => b.of[c.id] === c.chord && b.byChord[c.chord] === c.id), "the defaults stand");
}

// A menu row given a free chord is run by it, and says so.
{
  const g = giveChord({ row: "flip-h" }, "mod+alt+h", {}, {});
  const b = boundChords(g.commandKeys, g.menuKeys);
  check(b.menuByChord["mod+alt+h"] === "flip-h" && b.menuOf["flip-h"] === "mod+alt+h", "a row takes a free chord");
  check(Object.keys(g.commandKeys).length === 0, "and no command is touched");
}

// A menu row given a command's chord takes it; the command is left with
// none, since the row had none to give back.
{
  const g = giveChord({ row: "flip-h" }, "mod+g", {}, {});
  const b = boundChords(g.commandKeys, g.menuKeys);
  check(b.menuByChord["mod+g"] === "flip-h", "the row has ctrl+g");
  check(b.of.group === "" && b.byChord["mod+g"] === undefined, `group has none (${JSON.stringify(b.of.group)})`);
  // Put back, group takes its chord back from the row.
  const r = restoreChord("group", g.commandKeys, g.menuKeys);
  const b2 = boundChords(r.commandKeys, r.menuKeys);
  check(b2.of.group === "mod+g" && b2.menuOf["flip-h"] === undefined, "restored, group has it again and the row none");
}

// Two commands swap: save takes group's chord, group takes save's.
{
  const g = giveChord({ command: "save" }, "mod+g", {}, {});
  const b = boundChords(g.commandKeys, g.menuKeys);
  check(b.of.save === "mod+g" && b.of.group === "mod+s", `a swap (${b.of.save}, ${b.of.group})`);
}

// A row that had a chord swaps it with the row it takes from.
{
  let k = giveChord({ row: "a" }, "mod+alt+1", {}, {});
  k = giveChord({ row: "b" }, "mod+alt+2", k.commandKeys, k.menuKeys);
  k = giveChord({ row: "a" }, "mod+alt+2", k.commandKeys, k.menuKeys);
  const b = boundChords(k.commandKeys, k.menuKeys);
  check(b.menuOf.a === "mod+alt+2" && b.menuOf.b === "mod+alt+1", `rows swap (${JSON.stringify(b.menuOf)})`);
}
// A command that takes a row's chord does not hand the row its own: a
// row not in the menus just then took Ctrl+G unseen, and ran for Group.
{
  let k = giveChord({ row: "copy-as-image" }, "mod+shift+k", {}, {});
  k = giveChord({ command: "group" }, "mod+shift+k", k.commandKeys, k.menuKeys);
  const b = boundChords(k.commandKeys, k.menuKeys);
  check(b.of.group === "mod+shift+k" && !b.menuOf["copy-as-image"], `the row lets it go, and takes nothing (${JSON.stringify(b.menuOf)})`);
  check(b.byChord["mod+g"] === undefined && b.menuByChord["mod+g"] === undefined, "and Ctrl+G is nobody's");
}

// An empty chord takes one away: from a command, which keeps that
// through a reload as an empty string, and from a row.
{
  let k = giveChord({ command: "duplicate" }, "", {}, {});
  check(k.commandKeys.duplicate === "", "a command given none says so");
  const b = boundChords(k.commandKeys, k.menuKeys);
  check(b.of.duplicate === "" && b.byChord["mod+j"] === undefined, "and nothing runs it");
  k = giveChord({ row: "a" }, "mod+alt+9", k.commandKeys, k.menuKeys);
  k = giveChord({ row: "a" }, "", k.commandKeys, k.menuKeys);
  check(!("a" in k.menuKeys), "a row given none is forgotten");
}

// A rebinding that only says the default again is not kept.
{
  let k = giveChord({ command: "save" }, "mod+alt+s", {}, {});
  k = giveChord({ command: "save" }, "mod+s", k.commandKeys, k.menuKeys);
  check(Object.keys(k.commandKeys).length === 0, `back at the default, nothing is kept (${JSON.stringify(k.commandKeys)})`);
}

// A chord given back with Backspace leaves no command without a key:
// Undo on mod+shift+z (Redo took mod+z), Save on mod+z (Redo took
// mod+s), then Undo restored — Save takes Undo's chord in exchange.
{
  let k = giveChord({ command: "undo" }, "mod+shift+z", {}, {});
  k = giveChord({ command: "save" }, "mod+z", k.commandKeys, k.menuKeys);
  k = restoreChord("undo", k.commandKeys, k.menuKeys);
  const b = boundChords(k.commandKeys, k.menuKeys);
  check(b.of.undo === "mod+z", `undo has its own chord back (${b.of.undo})`);
  for (const id of ["undo", "redo", "save"]) check(!!b.of[id], `and ${id} still has a chord (${JSON.stringify(k.commandKeys)})`);
}

// Put back with both chords free, each goes back to its own: the
// export window took save's chord and save another; save restored, the
// export window is its own again rather than keeping save's spare.
{
  let k = giveChord({ command: "export-window" }, "mod+alt+e", {}, {});
  k = giveChord({ command: "save" }, "mod+alt+e", k.commandKeys, k.menuKeys);
  let b = boundChords(k.commandKeys, k.menuKeys);
  check(b.of.save === "mod+alt+e" && b.of["export-window"] === "mod+s", `handed over (${b.of.save}, ${b.of["export-window"]})`);
  k = restoreChord("save", k.commandKeys, k.menuKeys);
  b = boundChords(k.commandKeys, k.menuKeys);
  check(
    b.of.save === "mod+s" && b.of["export-window"] === "mod+shift+e",
    `both their own again (${b.of.save}, ${b.of["export-window"]})`,
  );
}

// Rows' chords that could not be given are passed over on the way in.
{
  const b = boundChords({}, { a: "k", b: "mod+alt+k" });
  check(b.menuOf.a === undefined && b.menuOf.b === "mod+alt+k", "a stored chord a tool owns is passed over");
}

// A chord kept as the sign shift made of a digit is read as the digit,
// which is what pressing it gives now.
{
  const b = boundChords({ "zoom-fit": "mod+shift+!" }, { r: "mod+alt+shift+@" });
  check(b.of["zoom-fit"] === "mod+shift+1", `a command's old chord is pressable (${b.of["zoom-fit"]})`);
  check(b.menuOf.r === "mod+alt+shift+2", `and a row's (${b.menuOf.r})`);
}

// Each default chord is pressed by the key that prints it, wherever a
// layout puts that key: every one on every layout that has the sign bare.
{
  const codes =
    "Backquote Digit1 Digit2 Digit3 Digit4 Digit5 Digit6 Digit7 Digit8 Digit9 Digit0 Minus Equal KeyQ KeyW KeyE KeyR KeyT KeyY KeyU KeyI KeyO KeyP BracketLeft BracketRight Backslash KeyA KeyS KeyD KeyF KeyG KeyH KeyJ KeyK KeyL Semicolon Quote IntlBackslash KeyZ KeyX KeyC KeyV KeyB KeyN KeyM Comma Period Slash".split(" ");
  const layouts = {
    US: "`1234567890-=qwertyuiop[]\\asdfghjkl;'<zxcvbnm,./",
    Dvorak: "`1234567890[]',.pyfgcrl/=\\aoeuidhtns-<;qjkxbmwvz",
    Colemak: "`1234567890-=qwfpgjluy;[]\\arstdhneio'<zxcvbkm,./",
    German: "_1234567890ß_qwertzuiopü+#asdfghjklöä<yxcvbnm,.-",
    French: "²&é\"'(-è_çà)=azertyuiop_$*qsdfghjklmù<wxcvbn,;:!",
    Belgian: "²&é\"'(§è!çà)-azertyuiop_$µqsdfghjklmù<wxcvbn,;:=",
    TurkishQ: "\"1234567890*-qwertyuıopğü,asdfghjklşi<zxcvbnmöç.",
    Bepo: "$\"«»()@+-/*=%bépoè^vdljzwauie,ctsrnmçêàyx.k’qghf",
  };
  const shift = { "[": "{", "]": "}", "/": "?" };
  for (const [name, keys] of Object.entries(layouts)) {
    for (const c of COMMANDS) {
      const parts = c.chord.split("+");
      const key = parts.pop();
      const at = [...keys].indexOf(key);
      const held = parts.includes("shift");
      // (A bracket or a slash made with shift or AltGr is another matter.)
      if (at < 0 || (held && !/[a-z]/.test(key) && !["US", "Dvorak", "Colemak"].includes(name))) continue;
      const ev = {
        key: held ? (shift[key] ?? key.toUpperCase()) : key,
        code: codes[at],
        ctrlKey: parts.includes("mod"),
        altKey: parts.includes("alt"),
        shiftKey: held,
        metaKey: false,
        getModifierState: () => false,
      };
      check(chordFromEvent(ev) === c.chord, `${name}: ${c.chord} is read as ${chordFromEvent(ev)}`);
    }
  }
  const pressed = (key, code, more = {}) =>
    chordFromEvent({ key, code, ctrlKey: true, altKey: false, shiftKey: false, metaKey: false, getModifierState: () => false, ...more });
  check(pressed(";", "Comma") === "mod+;", "a French ; is ;");
  check(pressed("$", "BracketRight") === "mod+]", "and its $, where a US keyboard has ], stands for that");
  check(pressed("я", "KeyZ") === "mod+z", "a Cyrillic letter is the key it stands on");
  check(pressed("?", "Digit7", { shiftKey: true }) === "mod+shift+7", "a Russian Shift+7 is the digit, whatever it prints");
  check(!repeatsWhileHeld("group") && !repeatsWhileHeld("keys-sheet") && repeatsWhileHeld("undo"), "only undo and its like go on held");
}

// Rows that ship with a chord give way to any a person gave anything, and are
// taken off theirs by being given none.
{
  const plain = boundChords({}, {});
  check(plain.menuByChord["mod+l"] === "Adjustment-levels" && plain.shipped.has("mod+l"), "Levels ships with Ctrl+L");
  const taken = boundChords({ duplicate: "mod+l" }, {});
  check(taken.byChord["mod+l"] === "duplicate" && !taken.menuOf["Adjustment-levels"], "a command given it has it");
  const row = giveChord({ row: "x" }, "mod+l", {}, {});
  check(boundChords(row.commandKeys, row.menuKeys).menuByChord["mod+l"] === "x", "and a row given it");
  const none = giveChord({ row: "Adjustment-levels" }, "", {}, {});
  check(none.menuKeys["Adjustment-levels"] === "" && !boundChords({}, none.menuKeys).menuByChord["mod+l"], "and given none, it has none");
  const back = restoreRow("Adjustment-levels", none.commandKeys, none.menuKeys);
  check(boundChords(back.commandKeys, back.menuKeys).shipped.has("mod+l"), "put back, it ships with it again");
  const from = giveChord({ command: "duplicate" }, "mod+l", {}, {});
  const won = restoreRow("Adjustment-levels", from.commandKeys, from.menuKeys);
  const after = boundChords(won.commandKeys, won.menuKeys);
  check(after.menuOf["Adjustment-levels"] === "mod+l" && after.byChord["mod+l"] !== "duplicate", "taken back from a command that had it");
  const other = giveChord({ row: "Adjustment-levels" }, "mod+alt+l", {}, {});
  const b = boundChords(other.commandKeys, other.menuKeys);
  check(b.menuOf["Adjustment-levels"] === "mod+alt+l" && !b.menuByChord["mod+l"] && !b.shipped.has("mod+alt+l"), "or another");
}

if (fails.length) {
  for (const f of fails) console.error("FAIL:", f);
  process.exit(1);
}
console.log(`commands: ${ran} checks passed`);
