/**
 * Faces the engine has, given to the page as well.
 *
 * The box typed in over a block of text lies its own letters, unseen, over the
 * ones the engine draws, so that a press finds the letter under it. In a face a
 * person added, or one a file carried, the page had no such face and laid the
 * words in another: a press before "Friday" put the caret two letters into it.
 *
 * The page's own faces are in the style sheet; the rest are handed over as
 * they are first typed in, under a name of their own that no face on the
 * machine can answer to.
 */

/** The faces the style sheet has. */
const OWN = new Set([
  "DejaVu Sans",
  "DejaVu Sans Bold",
  "DejaVu Serif",
  "DejaVu Sans Mono",
  "DejaVu Sans Mono Oblique",
]);

export const isPagesOwn = (name: string): boolean => OWN.has(name);

const given = new Map<string, string>();

/** What a style sheet calls the face registered as `name`, handing its file
 * to the page the first time it is asked for; null where it cannot be had. */
export function pageFamily(name: string, file: (name: string) => Uint8Array): string | null {
  const known = given.get(name);
  if (known) return known;
  if (typeof FontFace === "undefined" || typeof document === "undefined") return null;
  const bytes = file(name);
  if (bytes.length === 0) return null;
  const family = `chitrakar-face-${given.size + 1}`;
  given.set(name, family);
  // (A copy of its own: the engine's memory may move under a view of it.)
  const face = new FontFace(family, new Uint8Array(bytes).buffer);
  document.fonts.add(face);
  // One the browser will not read is as it was before: another face's.
  face.load().catch(() => document.fonts.delete(face));
  return family;
}
