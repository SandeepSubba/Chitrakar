/** What words copied out of a page or a word processor say of themselves
 * beside their letters: bold, italics, lines under and through, and which
 * paragraphs are a list's. Read from the HTML that comes with them, and
 * trusted only where its letters are the plain text's own. */
import { colorToHex, type AuthoredColor, type TextList } from "./engine";
import type { StyledWords, Styling } from "./runs";

/** A stretch's look as a style, where it is not its block's. */
function cssOf(own: Styling, block: Styling): string {
  const rules: string[] = [];
  if (own.fill) rules.push(`color:${colorToHex(own.fill as AuthoredColor).slice(0, 7)}`);
  if (own.bold === false && block.bold) rules.push("font-weight:normal");
  if (own.italic === false && block.italic) rules.push("font-style:normal");
  if (typeof own.font === "string" && own.font) rules.push(`font-family:'${own.font.replace(/['\\;]/g, "")}'`);
  if (typeof own.size === "number" && typeof block.size === "number" && block.size > 0) rules.push(`font-size:${Math.round((own.size / block.size) * 100)}%`);
  return rules.join(";");
}

/** The editor's own words written out for the clipboard: as a page says
 * them for others, and all their looks for this one. */
export function wordsAsHtml(said: StyledWords): string {
  const safe = (s: string) =>
    s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;");
  let html = "";
  let at = 0;
  const plain = (to: number) => {
    html += safe(said.text.slice(at, to)).replace(/\n/g, "<br>");
    at = to;
  };
  for (const { from, to, styling } of said.spans) {
    plain(from);
    // What it says that a tag does not: its own colour and font, and not being
    // what the block is ("normal" in a bold heading came out bold).
    const own = cssOf(styling, said.block ?? {});
    if (own) html += `<span style="${safe(own)}">`;
    const tags = (["bold", "italic", "underline", "strike"] as const).filter((k) => styling[k]).map((k) => ({ bold: "b", italic: "i", underline: "u", strike: "s" })[k]);
    html += tags.map((t) => `<${t}>`).join("");
    plain(to);
    html += tags.reverse().map((t) => `</${t}>`).join("");
    if (own) html += "</span>";
  }
  plain(said.text.length);
  // What the block says of them all, as a style another program reads: a red
  // heading went out plain, though each bold word in it was said.
  const { fill, bold, italic, underline, strike, font } = said.block ?? {};
  const lines = [underline && "underline", strike && "line-through"].filter(Boolean).join(" ");
  const style = [
    "white-space:pre-wrap",
    fill && `color:${colorToHex(fill as AuthoredColor).slice(0, 7)}`,
    bold && "font-weight:bold",
    italic && "font-style:italic",
    lines && `text-decoration:${lines}`,
    font && `font-family:'${String(font).replace(/['\\;]/g, "")}'`,
  ]
    .filter(Boolean)
    .join(";");
  return `<span data-chitrakar-text="${safe(JSON.stringify(said))}" style="${safe(style)}">${html}</span>`;
}

/** The editor's own words read back out of it; null for anybody else's. */
export function wordsFromHtml(html: string, plain: string): StyledWords | null {
  if (!html.includes("data-chitrakar-text")) return null;
  try {
    const at = new DOMParser().parseFromString(html, "text/html").querySelector("[data-chitrakar-text]");
    const said = JSON.parse(at?.getAttribute("data-chitrakar-text") ?? "null") as StyledWords | null;
    const lines = (s: string) => s.replace(/\r\n?/g, "\n");
    if (!said || typeof said.text !== "string" || !Array.isArray(said.spans) || lines(plain) !== said.text) return null;
    const spans = said.spans.filter(
      (s) => Number.isInteger(s?.from) && Number.isInteger(s?.to) && 0 <= s.from && s.from < s.to && s.to <= said.text.length && !!s.styling && typeof s.styling === "object",
    );
    const block = said.block && typeof said.block === "object" ? { block: said.block } : {};
    return { text: said.text, spans, ...block };
  } catch {
    return null;
  }
}

const BLOCKS = new Set("P DIV H1 H2 H3 H4 H5 H6 LI UL OL BLOCKQUOTE PRE TR TABLE SECTION ARTICLE HEADER FOOTER DT DD FIGCAPTION".split(" "));
const LEFT_OUT = new Set("STYLE SCRIPT HEAD TITLE META LINK TEMPLATE NOSCRIPT".split(" "));

export function styledFromHtml(html: string, plain: string): StyledWords | null {
  if (!html || typeof DOMParser === "undefined") return null;
  // (A clipboard's own marks of where what was picked begins and ends.)
  const doc = new DOMParser().parseFromString(html, "text/html");
  let text = "";
  const spans: StyledWords["spans"] = [];
  const letters = (words: string, look: Styling) => {
    if (!words) return;
    const from = text.length;
    text += words;
    if (Object.values(look).every((v) => !v)) return;
    const last = spans[spans.length - 1];
    if (last && last.to === from && JSON.stringify(last.styling) === JSON.stringify(look)) last.to = text.length;
    else spans.push({ from, to: text.length, styling: look });
  };
  const newLine = () => {
    text = text.replace(/ +$/, "");
    if (text !== "" && !text.endsWith("\n")) text += "\n";
  };
  const walk = (node: Node, look: Styling, pre: boolean) => {
    if (node.nodeType === 3) {
      const said = node.nodeValue ?? "";
      if (pre) return letters(said.replace(/\r\n?/g, "\n"), look);
      let words = said.replace(/[\t\n\f\r ]+/g, " ");
      if (words.startsWith(" ") && (text === "" || /[\s]$/.test(text))) words = words.slice(1);
      return letters(words, look);
    }
    if (!(node instanceof Element) || LEFT_OUT.has(node.tagName)) return;
    const style = (node.getAttribute("style") ?? "").toLowerCase();
    // Word's own bullet or number, written out before an item.
    if (/mso-list:\s*ignore/.test(style)) return;
    if (node.tagName === "BR") {
      text += "\n";
      return;
    }
    const tag = node.tagName;
    const now: Styling = { ...look };
    const on = (key: "bold" | "italic" | "underline" | "strike", is: boolean) => {
      if (is) now[key] = true;
      else delete now[key];
    };
    if (tag === "B" || tag === "STRONG" || /^H[1-6]$/.test(tag)) on("bold", true);
    if (tag === "I" || tag === "EM") on("italic", true);
    if (tag === "U") on("underline", true);
    if (tag === "S" || tag === "STRIKE" || tag === "DEL") on("strike", true);
    const weight = /(?:^|;)\s*font-weight:\s*([a-z0-9]+)/.exec(style)?.[1];
    if (weight) on("bold", weight === "bold" || weight === "bolder" || Number(weight) >= 600);
    const slope = /(?:^|;)\s*font-style:\s*([a-z]+)/.exec(style)?.[1];
    if (slope) on("italic", slope === "italic" || slope === "oblique");
    const line = /(?:^|;)\s*text-decoration(?:-line)?:\s*([^;]+)/.exec(style)?.[1];
    if (line) {
      if (line.includes("underline")) on("underline", true);
      if (line.includes("line-through")) on("strike", true);
    }
    const block = BLOCKS.has(tag);
    if (block) newLine();
    if (tag === "LI") {
      const list: TextList = node.parentElement?.tagName === "OL" ? "Numbered" : "Bullet";
      now.list = list;
    } else if (tag === "P" && /mso-list:\s*l\d/.test(style)) {
      const mark = [...node.querySelectorAll("[style]")].find((e) => /mso-list:\s*ignore/i.test(e.getAttribute("style") ?? ""));
      now.list = /^\s*\(?[0-9a-z]{1,3}[.)]/i.test(mark?.textContent ?? "") ? "Numbered" : "Bullet";
    }
    for (const child of [...node.childNodes]) walk(child, now, pre || tag === "PRE" || /white-space:\s*pre/.test(style));
    if ((tag === "TD" || tag === "TH") && node.nextElementSibling) {
      text = text.replace(/[ \n]+$/, "") + "\t";
    } else if (block) newLine();
  };
  walk(doc.body, {}, false);
  text = text.replace(/\n+$/, "");
  const kept = spans
    .map((s) => ({ ...s, to: Math.min(s.to, text.length) }))
    .filter((s) => s.from < s.to);
  if (kept.length === 0) return null;
  // The same letters as the plain text has, or that is what is pasted: a
  // page may say one thing and copy another.
  const bare = (s: string) => s.replace(/^[ \t]*(?:[•·▪◦o§\u2013-]|\(?[0-9a-z]{1,3}[.)])[ \t]+/gim, "").replace(/\s+/g, "");
  if (bare(text) !== bare(plain)) return null;
  return { text, spans: kept };
}
