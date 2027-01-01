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
  /** The family whose other weights are listed under it. */
  const [open, setOpen] = useState<string | null>(null);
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
  // The weights beside its plain and bold under the family picked, and under
  // each where the name typed leaves few.
  const rows = useMemo(() => {
    const words = asked.toLowerCase().split(/\s+/).filter(Boolean);
    const cuts = (all ?? []).flatMap((f) => f.others ?? []);
    const named = words.length > 1 ? cuts.filter((f) => words.every((w) => f.family.toLowerCase().includes(w))) : [];
    const few = found.length <= 8;
    const out = found.flatMap((f) => [f, ...(few || f.family === open ? (f.others ?? []) : [])]);
    return [...out, ...named.filter((f) => !out.includes(f))];
  }, [all, found, asked, open]);
  const shown = rows.slice(0, SHOWN);
  const at = Math.min(picked, shown.length - 1);
  useEffect(() => {
    list.current?.querySelector(".picked")?.scrollIntoView({ block: "nearest" });
  }, [at]);
  // Its button, pressed, is greyed while the font is read and loses the keys
  // to the page: one that could not be read left Escape doing nothing.
  useEffect(() => {
    if (busy === null && !document.activeElement?.closest(".font-dialog, .ask-scrim")) find.current?.focus({ preventScroll: true });
  }, [busy]);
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
          } else if ((e.key === "ArrowRight" || e.key === "ArrowLeft") && shown[at]?.others && asked === "") {
            e.preventDefault();
            setOpen(e.key === "ArrowRight" ? shown[at]!.family : null);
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
            {shown.map((f, i) => {
              const cuts = f.others?.length ?? 0;
              const isOpen = cuts > 0 && shown[i + 1] === f.others![0];
              return (
              <li
                key={f.family}
                role="option"
                aria-selected={i === at}
                className={`${i === at ? "picked" : ""}${f.shown ? " font-cut" : ""}`}
                // (The keys stay with the window: a press on a row took them
                // to the page, and the arrows and Enter did nothing.)
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => {
                  setPicked(i);
                  find.current?.focus({ preventScroll: true });
                }}
                onDoubleClick={() => !busy && onUse(f)}
              >
                <span className="font-name">
                  {f.family}
                  {cuts > 0 && !isOpen && (
                    <button
                      type="button"
                      className="font-cuts"
                      tabIndex={-1}
                      title={`${f.family} in ${f.others!.map((o) => o.family.slice(f.family.length + 1)).join(", ")}`}
                      onClick={(e) => {
                        e.stopPropagation();
                        setPicked(i);
                        setOpen(f.family);
                      }}
                      onDoubleClick={(e) => e.stopPropagation()}
                    >
                      +{cuts} {cuts === 1 ? "weight" : "weights"}
                    </button>
                  )}
                </span>
                <span
                  className="font-sample"
                  style={{
                    fontFamily: `"${(f.shown?.family ?? f.family).replace(/["\\]/g, "\\$&")}"`,
                    fontWeight: f.shown?.weight,
                  }}
                >
                  {sample}
                </span>
              </li>
              );
            })}
            {rows.length > shown.length && <li className="font-more">and {rows.length - shown.length} more: type part of the name</li>}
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
