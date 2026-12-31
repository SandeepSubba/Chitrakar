/** The fonts on this computer, to set text in. */
import { useEffect, useMemo, useRef, useState } from "react";
import { localFamilies, type LocalFamily } from "./localFonts";

/** How many are drawn at once: each in its own face, a thousand of them held
 * the window up. */
const SHOWN = 120;

export function FontDialog({
  text,
  busy,
  onUse,
  onFile,
  onClose,
}: {
  /** The words the text is, to show each face in. */
  text: string;
  /** The family being read, while it is. */
  busy: string | null;
  onUse: (family: LocalFamily) => void;
  onFile: () => void;
  onClose: () => void;
}) {
  const [all, setAll] = useState<LocalFamily[] | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const [asked, setAsked] = useState("");
  const [picked, setPicked] = useState(0);
  const list = useRef<HTMLUListElement>(null);
  const find = useRef<HTMLInputElement>(null);
  useEffect(() => {
    let there = true;
    localFamilies().then(
      (f) => there && setAll(f),
      (err) => there && setFailed(err instanceof Error ? err.message : String(err)),
    );
    return () => {
      there = false;
    };
  }, []);
  const found = useMemo(() => {
    const words = asked.toLowerCase().split(/\s+/).filter(Boolean);
    return (all ?? []).filter((f) => words.every((w) => f.family.toLowerCase().includes(w)));
  }, [all, asked]);
  const shown = found.slice(0, SHOWN);
  const at = Math.min(picked, shown.length - 1);
  useEffect(() => {
    list.current?.querySelector(".picked")?.scrollIntoView({ block: "nearest" });
  }, [at]);
  const sample = text.trim().slice(0, 28) || "The quick brown fox";
  return (
    <div className="modal-scrim" onPointerDown={(e) => e.target === e.currentTarget && onClose()}>
      <div
        className="modal font-dialog"
        role="dialog"
        aria-modal="true"
        aria-label="Fonts on this computer"
        onKeyDown={(e) => {
          if (e.key === "Escape") {
            e.stopPropagation();
            onClose();
          } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
            e.preventDefault();
            setPicked(Math.max(0, Math.min(shown.length - 1, at + (e.key === "ArrowDown" ? 1 : -1))));
          } else if (e.key === "Enter" && !(e.target instanceof HTMLButtonElement) && shown[at] && !busy) {
            e.preventDefault();
            onUse(shown[at]);
          }
        }}
      >
        <h2>Fonts on this computer</h2>
        <input
          ref={find}
          type="search"
          autoFocus
          value={asked}
          placeholder="Find a font"
          aria-label="Find a font"
          onChange={(e) => {
            setAsked(e.target.value);
            setPicked(0);
          }}
        />
        {failed !== null ? (
          <p className="modal-aside" role="status">
            The fonts could not be listed ({failed}). Allow this page to use them in the browser's settings for it, or
            add one from its file.
          </p>
        ) : all === null ? (
          <p className="modal-aside" role="status">
            Looking…
          </p>
        ) : (
          <ul ref={list} className="font-list" role="listbox" aria-label="Fonts">
            {shown.map((f, i) => (
              <li
                key={f.family}
                role="option"
                aria-selected={i === at}
                className={i === at ? "picked" : ""}
                // (The keys stay with the window: a press on a row took them
                // to the page, and the arrows and Enter did nothing.)
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => {
                  setPicked(i);
                  find.current?.focus({ preventScroll: true });
                }}
                onDoubleClick={() => !busy && onUse(f)}
              >
                <span className="font-name">{f.family}</span>
                <span className="font-sample" style={{ fontFamily: `"${f.family.replace(/["\\]/g, "\\$&")}"` }}>
                  {sample}
                </span>
              </li>
            ))}
            {found.length > shown.length && <li className="font-more">and {found.length - shown.length} more: type part of the name</li>}
            {found.length === 0 && <li className="font-more">{all.length === 0 ? "None were given." : "None is called that."}</li>}
          </ul>
        )}
        <div className="modal-actions">
          <button type="button" className="mask-button" onClick={onFile}>
            From a file…
          </button>
          <button type="button" className="mask-button" onClick={onClose}>
            Cancel
          </button>
          <button
            type="button"
            className="mask-button primary"
            disabled={!shown[at] || busy !== null}
            onClick={() => shown[at] && onUse(shown[at])}
          >
            {busy !== null ? `Reading ${busy}…` : "Use it"}
          </button>
        </div>
      </div>
    </div>
  );
}
