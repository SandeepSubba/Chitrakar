/** Icon set for the chrome: one stroke weight, one 24-unit grid, all drawn
 * in `currentColor` so a button's state (hover, active, disabled) colours
 * its glyph without a second rule. Kept as paths rather than a font or
 * sprite sheet so the bundle stays a single file and nothing loads late. */

export type IconName =
  | "keyboard"
  | "palette"
  | "move"
  | "hand"
  | "zoom"
  | "more"
  | "marquee"
  | "marqueeEllipse"
  | "lasso"
  | "wand"
  | "rect"
  | "ellipse"
  | "pen"
  | "node"
  | "knife"
  | "text"
  | "undo"
  | "redo"
  | "fit"
  | "zoomIn"
  | "zoomOut"
  | "proof"
  | "gamut"
  | "newDoc"
  | "open"
  | "image"
  | "save"
  | "export"
  | "profile"
  | "check"
  | "raise"
  | "lower"
  | "group"
  | "ungroup"
  | "clip"
  | "frame"
  | "instance"
  | "foldOpen"
  | "foldClosed"
  | "brush"
  | "duplicate"
  | "shadow"
  | "crop"
  | "line"
  | "polygon"
  | "star"
  | "shapes"
  | "grip"
  | "layers"
  | "turnRight"
  | "turnLeft"
  | "copy"
  | "cut"
  | "paste"
  | "selectAll"
  | "actualSize"
  | "union"
  | "subtract"
  | "intersect"
  | "exclude"
  | "trash"
  | "eye"
  | "eyeOff"
  | "mask"
  | "fill"
  | "gradient"
  | "group-layer"
  | "adjust"
  | "filter"
  | "alignLeft"
  | "alignCenterH"
  | "alignRight"
  | "textJustify"
  | "alignTop"
  | "alignMiddleV"
  | "alignBottom"
  | "distributeH"
  | "distributeV"
  | "flipH"
  | "flipV"
  | "units"
  | "lock"
  | "unlock"
  | "eyedropper"
  | "paint"
  | "eraser"
  | "clone"
  | "heal"
  | "selectNone"
  | "selectInverse"
  | "feather"
  | "menu";

const PATHS: Record<IconName, JSX.Element> = {
  // Three bars: the menus, folded into one drawer on a phone.
  menu: (
    <>
      <path d="M4 7h16" />
      <path d="M4 12h16" />
      <path d="M4 17h16" />
    </>
  ),
  // A pipette: the barrel down to a tip, with the bulb at the top.
  eyedropper: (
    <>
      <path d="M4 20l1-3.5L14.5 7l2 2L7 18.5z" />
      <path d="M13.5 5.5l3 3" />
      <path d="M15 4l5 5" />
    </>
  ),
  // A padlock, shut and open.
  lock: (
    <>
      <rect x="5" y="11" width="14" height="10" rx="2" />
      <path d="M8 11V7a4 4 0 0 1 8 0v4" />
    </>
  ),
  unlock: (
    <>
      <rect x="5" y="11" width="14" height="10" rx="2" />
      <path d="M8 11V7a4 4 0 0 1 7.5-2" />
    </>
  ),
  // A ruler: a bar with its ticks.
  units: (
    <>
      <rect x="3" y="8" width="18" height="8" rx="1" />
      <path d="M7 8v3M11 8v4M15 8v3M19 8v4" />
    </>
  ),
  // Mirror: a shape and its reflection either side of a dashed axis.
  flipH: (
    <>
      <path d="M12 3v18" strokeDasharray="2 2" />
      <path d="M9 7l-5 5 5 5z" />
      <path d="M15 7l5 5-5 5z" />
    </>
  ),
  flipV: (
    <>
      <path d="M3 12h18" strokeDasharray="2 2" />
      <path d="M7 9l5-5 5 5z" />
      <path d="M7 15l5 5 5-5z" />
    </>
  ),
  // Tools
  line: <path d="M4 20L20 4" />,
  polygon: <path d="M12 3l7.8 5.7-3 9.2H7.2l-3-9.2z" />,
  star: <path d="M12 3l2.6 6.1 6.6.5-5 4.3 1.5 6.4L12 17l-5.7 3.3 1.5-6.4-5-4.3 6.6-.5z" />,
  // A triangle over a circle: the library of shapes.
  shapes: (
    <>
      <path d="M4 15l5-9 5 9z" />
      <circle cx="15.5" cy="15.5" r="4.5" />
    </>
  ),
  // Two short rows of dots: what a thing that can be picked up and
  // carried has looked like for as long as there have been palettes.
  grip: (
    <>
      <path d="M9 6h.01M15 6h.01M9 12h.01M15 12h.01M9 18h.01M15 18h.01" />
    </>
  ),
  // Three sheets, one over the other: what a stack of layers looks like
  // everywhere it is drawn.
  layers: <path d="M12 3l9 5-9 5-9-5 9-5M3 13l9 5 9-5M3 17l9 4 9-4" />,
  turnRight: (
    <>
      <path d="M20 12a8 8 0 1 1-2.34-5.66" />
      <path d="M20 4v4h-4" />
    </>
  ),
  turnLeft: (
    <>
      <path d="M4 12a8 8 0 1 0 2.34-5.66" />
      <path d="M4 4v4h4" />
    </>
  ),
  crop: (
    <>
      <path d="M6.5 2.5v15h15" />
      <path d="M2.5 6.5h15v15" />
    </>
  ),
  move: <path d="M5 3l14 8-6 1.6L10.5 19z" />,
  // A hand, open: the tool that carries the view rather than anything on
  // it.
  hand: (
    <>
      <path d="M8 12.5V6.5a1.5 1.5 0 0 1 3 0V11" />
      <path d="M11 11V4.5a1.5 1.5 0 0 1 3 0V11" />
      <path d="M14 11V6a1.5 1.5 0 0 1 3 0v6.5" />
      <path d="M17 12.5V9a1.5 1.5 0 0 1 3 0v6a6 6 0 0 1-6 6h-2.2a5 5 0 0 1-4.2-2.3L4.6 14a1.4 1.4 0 0 1 2.3-1.6L8 14" />
    </>
  ),
  // A glass with nothing in it: the zoom-in and zoom-out glyphs carry a
  // plus and a minus, and this is the tool that does either.
  zoom: (
    <>
      <circle cx="11" cy="11" r="6" />
      <path d="M15.5 15.5L20 20" />
    </>
  ),
  // Three dots: the slot at the end of the rail that holds the tools put
  // away from it.
  more: (
    <>
      <circle cx="6" cy="12" r="1.4" fill="currentColor" stroke="none" />
      <circle cx="12" cy="12" r="1.4" fill="currentColor" stroke="none" />
      <circle cx="18" cy="12" r="1.4" fill="currentColor" stroke="none" />
    </>
  ),
  rect: <rect x="4" y="6" width="16" height="12" rx="1.5" />,
  // A curve with its anchors showing: the node tool.
  node: (
    <>
      <path d="M5 17C8 7 16 17 19 7" />
      <rect x="3" y="15" width="4" height="4" />
      <rect x="17" y="5" width="4" height="4" />
    </>
  ),
  // A blade on a slant, and the line it leaves: the knife.
  knife: (
    <>
      <path d="M6 18 17.5 6.5a2 2 0 0 1 2.8 2.8L9 20.5z" />
      <path d="M3 21l3-3" />
    </>
  ),
  // A box with its lines drawing apart: a ramp from dense to sparse.
  gradient: (
    <>
      <rect x="4" y="6" width="16" height="12" rx="1.5" />
      <path d="M7 6v12M9.5 6v12M13 6v12" />
    </>
  ),
  fill: (
    <>
      <path d="M4 13.5 11 6.5l6.5 6.5-7 7z" />
      <path d="M20 16.5c0 1.1-.7 2-1.7 2s-1.8-.9-1.8-2 1.8-3 1.8-3 1.7 1.9 1.7 3z" />
    </>
  ),
  // The three that pick a region out of the page. Dashed, because that
  // is what a selection looks like once it is made, and because it is
  // the one thing that tells them apart from the shapes they echo.
  marquee: <rect x="3.5" y="5.5" width="17" height="13" strokeDasharray="3 2" />,
  marqueeEllipse: (
    <ellipse cx="12" cy="12" rx="8.5" ry="6.5" strokeDasharray="3 2" />
  ),
  // Nothing picked: the marquee with a line through it.
  selectNone: (
    <>
      <rect x="3.5" y="5.5" width="17" height="13" strokeDasharray="3 2" />
      <path d="M5 19 19 5" />
    </>
  ),
  // The rest instead: the outside is what is picked, so the outside is
  // what is filled — which is the whole of what inverting means and is
  // not a thing a second marquee shape could say.
  selectInverse: (
    <>
      <path
        d="M2.5 4.5h19v15h-19z M7.5 8.5h9v7h-9z"
        fillRule="evenodd"
        fill="currentColor"
        opacity="0.3"
        stroke="none"
      />
      <rect x="2.5" y="4.5" width="19" height="15" />
      <rect x="7.5" y="8.5" width="9" height="7" strokeDasharray="3 2" />
    </>
  ),
  // A softened edge. Drawn as coverage falling away rather than as
  // rings around a centre: rings read as a target, which is a different
  // idea altogether, and what feathering does is exactly this — solid,
  // then less, then gone, across a band.
  feather: (
    <>
      <path d="M3.5 5.5h7.2v13H3.5z" fill="currentColor" stroke="none" />
      <path
        d="M10.7 5.5h3.1v13h-3.1z"
        fill="currentColor"
        stroke="none"
        opacity="0.6"
      />
      <path
        d="M13.8 5.5h3.1v13h-3.1z"
        fill="currentColor"
        stroke="none"
        opacity="0.34"
      />
      <path
        d="M16.9 5.5h3.1v13h-3.1z"
        fill="currentColor"
        stroke="none"
        opacity="0.15"
      />
    </>
  ),
  wand: (
    <>
      <path d="M4 20 14.5 9.5" />
      <path d="M13 8 16 11" />
      <path d="M18 3v3M18 9v3M14.5 6h2.5M19.5 6H22" />
    </>
  ),
  lasso: (
    <>
      <path
        d="M12 4c4.4 0 8 2.4 8 5.4S16.4 15 12 15s-8-2.5-8-5.6S7.6 4 12 4z"
        strokeDasharray="3 2"
      />
      <path d="M8.4 14.2c-.6 2.1-.2 3.6.9 4.4" />
    </>
  ),
  ellipse: <ellipse cx="12" cy="12" rx="8" ry="6" />,
  pen: (
    <>
      <path d="M5 19l1.2-4.2L15 6a2 2 0 0 1 2.8 2.8L9.2 17.8z" />
      <path d="M4.6 19.4l3.2-1" />
    </>
  ),
  heal: (
    <>
      <rect x="3" y="8.5" width="18" height="7" rx="3.5" transform="rotate(-45 12 12)" />
      <path d="M9.5 9.5l5 5" />
    </>
  ),
  clone: (
    <>
      <circle cx="8" cy="8" r="4" />
      <circle cx="16" cy="16" r="4" />
      <path d="M10.8 10.8l2.4 2.4" />
    </>
  ),
  paint: (
    <>
      <path d="M3.5 19.5c1.8-5.4 4.8-9.4 8.8-11.9" />
      <circle cx="16.5" cy="6.5" r="3" />
    </>
  ),
  eraser: (
    <>
      <path d="M8.5 20H20" />
      <path d="M4.6 16.4l7.8-7.8a2 2 0 0 1 2.8 0l3.2 3.2a2 2 0 0 1 0 2.8L13.6 20H7.4z" />
    </>
  ),
  brush: (
    <>
      <path d="M9.5 14.5c-1.6.6-2 2.2-2.2 3.6-.1.9-.8 1.5-1.7 1.6.9 1 2.2 1.4 3.5 1.1 1.7-.4 2.8-1.9 2.7-3.6" />
      <path d="M11 16.5L19.2 8a2 2 0 0 0-2.8-2.8L8 13.4" />
    </>
  ),
  text: (
    <>
      <path d="M5 6h14" />
      <path d="M12 6v13" />
      <path d="M9 19h6" />
    </>
  ),
  // History and view
  undo: (
    <>
      <path d="M4 10h9a5 5 0 0 1 0 10h-4" />
      <path d="M8 6l-4 4 4 4" />
    </>
  ),
  redo: (
    <>
      <path d="M20 10h-9a5 5 0 0 0 0 10h4" />
      <path d="M16 6l4 4-4 4" />
    </>
  ),
  fit: (
    <>
      <path d="M4 9V5h4" />
      <path d="M20 9V5h-4" />
      <path d="M4 15v4h4" />
      <path d="M20 15v4h-4" />
    </>
  ),
  zoomIn: (
    <>
      <circle cx="11" cy="11" r="6" />
      <path d="M15.5 15.5L20 20" />
      <path d="M11 8.5v5M8.5 11h5" />
    </>
  ),
  zoomOut: (
    <>
      <circle cx="11" cy="11" r="6" />
      <path d="M15.5 15.5L20 20" />
      <path d="M8.5 11h5" />
    </>
  ),
  // A painter's palette, its thumb hole and three dabs: how the chrome
  // looks, as distinct from how colour is managed (the eye below).
  palette: (
    <>
      <path d="M12 3.5c-4.9 0-8.5 3.6-8.5 8.2 0 4.4 3.6 8.8 8 8.8 1.4 0 2.1-.8 2.1-1.8 0-1.3-1.2-1.6-1.2-2.9 0-1 .8-1.7 1.9-1.7h2.2c2.3 0 4-1.6 4-4.1 0-3.7-3.8-6.5-8.5-6.5z" />
      <circle cx="7.8" cy="11" r="1.1" />
      <circle cx="10.5" cy="7.4" r="1.1" />
      <circle cx="15" cy="8" r="1.1" />
    </>
  ),
  // Colour management
  proof: (
    <>
      <path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z" />
      <circle cx="12" cy="12" r="2.5" />
    </>
  ),
  gamut: (
    <>
      <path d="M12 4.5l8.5 15h-17z" />
      <path d="M12 10v4" />
      <path d="M12 16.8v.2" />
    </>
  ),
  profile: (
    <>
      <circle cx="12" cy="12" r="7.5" />
      <path d="M12 4.5v15" />
      <path d="M4.5 12h15" />
    </>
  ),
  // Documents
  newDoc: (
    <>
      <path d="M13 4H7a1.5 1.5 0 0 0-1.5 1.5v13A1.5 1.5 0 0 0 7 20h10a1.5 1.5 0 0 0 1.5-1.5V9.5z" />
      <path d="M13 4v5.5h5.5" />
    </>
  ),
  open: (
    <path d="M3.5 18.5V6.5A1 1 0 0 1 4.5 5.5h4l2 2.5h8a1 1 0 0 1 1 1v9.5a1 1 0 0 1-1 1h-14a1 1 0 0 1-1-1z" />
  ),
  image: (
    <>
      <rect x="4" y="5.5" width="16" height="13" rx="1.5" />
      <circle cx="9" cy="10" r="1.5" />
      <path d="M4.5 16.5l4.5-4 3.5 3 3-2.5 4 3.5" />
    </>
  ),
  save: (
    <>
      <path d="M5 5.5h11L19 8.5v10a.5.5 0 0 1-.5.5h-13a.5.5 0 0 1-.5-.5z" />
      <path d="M8.5 5.5v4h6v-4" />
      <rect x="8" y="13" width="8" height="6" />
    </>
  ),
  export: (
    <>
      <path d="M12 4v10" />
      <path d="M8.5 10.5L12 14l3.5-3.5" />
      <path d="M5 16.5v2a1.5 1.5 0 0 0 1.5 1.5h11a1.5 1.5 0 0 0 1.5-1.5v-2" />
    </>
  ),
  check: <path d="M5 12.5l4.5 4.5L19 7.5" />,
  // Layer actions
  raise: (
    <>
      <path d="M12 19V6" />
      <path d="M7 11l5-5 5 5" />
    </>
  ),
  lower: (
    <>
      <path d="M12 5v13" />
      <path d="M7 13l5 5 5-5" />
    </>
  ),
  group: (
    <>
      <rect x="4" y="4" width="11" height="11" rx="1.5" />
      <path d="M9 19h9.5a1.5 1.5 0 0 0 1.5-1.5V8" />
    </>
  ),
  ungroup: (
    <>
      <rect x="3.5" y="3.5" width="9" height="9" rx="1.5" />
      <rect x="11.5" y="11.5" width="9" height="9" rx="1.5" />
    </>
  ),
  // The fold on a row that holds others: pointing down when it is open,
  // right when it is shut.
  foldOpen: <path d="M5 8.5l7 7 7-7" />,
  foldClosed: <path d="M8.5 5l7 7-7 7" />,
  // A live copy: one box behind another, joined by the link between.
  instance: (
    <>
      <rect x="3.5" y="3.5" width="10" height="10" rx="1.5" />
      <rect x="10.5" y="10.5" width="10" height="10" rx="1.5" />
      <path d="M9 9l6 6" />
    </>
  ),
  // An artboard: a page with crop marks, the way a frame is drawn.
  frame: (
    <>
      <path d="M7.5 2.5v19M16.5 2.5v19M2.5 7.5h19M2.5 16.5h19" />
    </>
  ),
  // Clipped to the layer below: the upper box hooked down onto the lower.
  clip: (
    <>
      <rect x="7.5" y="3.5" width="12" height="7" rx="1.5" />
      <rect x="4.5" y="13.5" width="12" height="7" rx="1.5" />
      <path d="M7.5 10.5v3" />
    </>
  ),
  // Layer kinds and row state
  eye: (
    <>
      <path d="M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z" />
      <circle cx="12" cy="12" r="2.5" />
    </>
  ),
  eyeOff: (
    <>
      <path d="M4 4l16 16" />
      <path d="M9.6 6.1A9.6 9.6 0 0 1 12 5.5c6 0 9.5 6.5 9.5 6.5a17 17 0 0 1-3.2 4" />
      <path d="M6.3 8.1A17.6 17.6 0 0 0 2.5 12S6 18.5 12 18.5c1.4 0 2.6-.3 3.7-.8" />
    </>
  ),
  mask: (
    <>
      <circle cx="12" cy="12" r="7.5" />
      <path d="M12 4.5a7.5 7.5 0 0 0 0 15z" fill="currentColor" stroke="none" />
    </>
  ),
  "group-layer": (
    <path d="M3.5 18.5V6.5A1 1 0 0 1 4.5 5.5h4l2 2.5h8a1 1 0 0 1 1 1v9.5a1 1 0 0 1-1 1h-14a1 1 0 0 1-1-1z" />
  ),
  adjust: (
    <>
      <path d="M5 7h14M5 12h14M5 17h14" />
      <circle cx="9" cy="7" r="2" />
      <circle cx="15" cy="12" r="2" />
      <circle cx="8" cy="17" r="2" />
    </>
  ),
  filter: (
    <>
      <path d="M4 5.5h16l-6.2 7.3v5.4l-3.6 2v-7.4z" />
    </>
  ),
  // Booleans: two overlapping shapes, with the part that survives filled.
  union: (
    <>
      <path
        d="M4 8.5A3.5 3.5 0 0 1 7.5 5h5A3.5 3.5 0 0 1 16 8.5v3A3.5 3.5 0 0 1 12.5 15h-5A3.5 3.5 0 0 1 4 11.5z"
        fill="currentColor"
        opacity="0.25"
      />
      <path
        d="M8 12.5A3.5 3.5 0 0 1 11.5 9h5A3.5 3.5 0 0 1 20 12.5v3A3.5 3.5 0 0 1 16.5 19h-5A3.5 3.5 0 0 1 8 15.5z"
        fill="currentColor"
        opacity="0.25"
      />
      <rect x="4" y="5" width="12" height="10" rx="3.5" />
      <rect x="8" y="9" width="12" height="10" rx="3.5" />
    </>
  ),
  subtract: (
    <>
      <path
        d="M4 8.5A3.5 3.5 0 0 1 7.5 5h5A3.5 3.5 0 0 1 16 8.5v.5H11.5A3.5 3.5 0 0 0 8 12.5V15H7.5A3.5 3.5 0 0 1 4 11.5z"
        fill="currentColor"
        opacity="0.35"
      />
      <rect x="4" y="5" width="12" height="10" rx="3.5" />
      <rect x="8" y="9" width="12" height="10" rx="3.5" strokeDasharray="3 3" />
    </>
  ),
  intersect: (
    <>
      <path d="M8 9h8v6H8z" fill="currentColor" opacity="0.35" />
      <rect x="4" y="5" width="12" height="10" rx="3.5" />
      <rect x="8" y="9" width="12" height="10" rx="3.5" />
    </>
  ),
  exclude: (
    <>
      <path
        d="M4 8.5A3.5 3.5 0 0 1 7.5 5h5A3.5 3.5 0 0 1 16 8.5v.5H8v6H7.5A3.5 3.5 0 0 1 4 11.5z"
        fill="currentColor"
        opacity="0.35"
      />
      <path
        d="M16 9h.5A3.5 3.5 0 0 1 20 12.5v3A3.5 3.5 0 0 1 16.5 19h-5A3.5 3.5 0 0 1 8 15.5V15h8z"
        fill="currentColor"
        opacity="0.35"
      />
      <rect x="4" y="5" width="12" height="10" rx="3.5" />
      <rect x="8" y="9" width="12" height="10" rx="3.5" />
    </>
  ),
  // Align and distribute: a rule plus the edges that meet it.
  alignLeft: (
    <>
      <path d="M4 4v16" />
      <rect x="7" y="6.5" width="12" height="4" rx="1" />
      <rect x="7" y="13.5" width="7" height="4" rx="1" />
    </>
  ),
  alignCenterH: (
    <>
      <path d="M12 4v16" />
      <rect x="6" y="6.5" width="12" height="4" rx="1" />
      <rect x="8.5" y="13.5" width="7" height="4" rx="1" />
    </>
  ),
  alignRight: (
    <>
      <path d="M20 4v16" />
      <rect x="5" y="6.5" width="12" height="4" rx="1" />
      <rect x="10" y="13.5" width="7" height="4" rx="1" />
    </>
  ),
  // Justified text: full lines meeting both rules, the last left short.
  textJustify: (
    <>
      <path d="M4 4v16M20 4v16" />
      <path d="M7 7.5h10M7 12h10M7 16.5h5" />
    </>
  ),
  alignTop: (
    <>
      <path d="M4 4h16" />
      <rect x="6.5" y="7" width="4" height="12" rx="1" />
      <rect x="13.5" y="7" width="4" height="7" rx="1" />
    </>
  ),
  alignMiddleV: (
    <>
      <path d="M4 12h16" />
      <rect x="6.5" y="6" width="4" height="12" rx="1" />
      <rect x="13.5" y="8.5" width="4" height="7" rx="1" />
    </>
  ),
  alignBottom: (
    <>
      <path d="M4 20h16" />
      <rect x="6.5" y="5" width="4" height="12" rx="1" />
      <rect x="13.5" y="10" width="4" height="7" rx="1" />
    </>
  ),
  distributeH: (
    <>
      <path d="M4 4v16M20 4v16" />
      <rect x="10" y="7" width="4" height="10" rx="1" />
    </>
  ),
  distributeV: (
    <>
      <path d="M4 4h16M4 20h16" />
      <rect x="7" y="10" width="10" height="4" rx="1" />
    </>
  ),
  // A shape with its own shadow cast behind it, offset the way the
  // default effect is.
  shadow: (
    <>
      <rect
        x="8"
        y="8"
        width="12"
        height="12"
        rx="1.5"
        fill="currentColor"
        stroke="none"
        opacity="0.45"
      />
      <rect x="4" y="4" width="12" height="12" rx="1.5" />
    </>
  ),
  copy: (
    <>
      <rect x="9" y="9" width="11" height="11" rx="1.5" />
      <path d="M15.5 5.5h-10a1 1 0 0 0-1 1v10" />
    </>
  ),
  cut: (
    <>
      <circle cx="6.5" cy="17.5" r="2.5" />
      <circle cx="17.5" cy="17.5" r="2.5" />
      <path d="M8.3 15.7L18 4M15.7 15.7L6 4" />
    </>
  ),
  paste: (
    <>
      <path d="M9 4.5H6.5a1.5 1.5 0 0 0-1.5 1.5v13A1.5 1.5 0 0 0 6.5 20.5h11a1.5 1.5 0 0 0 1.5-1.5V6a1.5 1.5 0 0 0-1.5-1.5H15" />
      <rect x="9" y="3" width="6" height="3.5" rx="1" />
    </>
  ),
  selectAll: (
    <>
      <path d="M4 8V5.5A1.5 1.5 0 0 1 5.5 4H8" />
      <path d="M16 4h2.5A1.5 1.5 0 0 1 20 5.5V8" />
      <path d="M20 16v2.5a1.5 1.5 0 0 1-1.5 1.5H16" />
      <path d="M8 20H5.5A1.5 1.5 0 0 1 4 18.5V16" />
      <path d="M11 4h2M11 20h2M4 11v2M20 11v2" />
    </>
  ),
  actualSize: (
    <>
      <rect x="4" y="6" width="16" height="12" rx="1.5" />
      <path d="M8.5 14.5v-5l-1.5 1" />
      <path d="M12.5 14.5h3M12.5 14.5v-2h3v-3h-3" />
    </>
  ),
  duplicate: (
    <>
      <rect x="8.5" y="8.5" width="11" height="11" rx="1.5" />
      <path d="M15.5 5.5h-11v11" />
    </>
  ),
  // A keyboard: what the Keys page of Preferences is about, where the
  // Text tool's "T" was taken for the Text tool.
  keyboard: (
    <>
      <rect x="2.5" y="6.5" width="19" height="11" rx="2" />
      <path d="M6 10h.01M9 10h.01M12 10h.01M15 10h.01M18 10h.01M6 13.5h.01M18 13.5h.01M9 14h6" />
    </>
  ),
  trash: (
    <>
      <path d="M4.5 7h15" />
      <path d="M9.5 7V5.5h5V7" />
      <path d="M6.5 7l.8 12.1a1.5 1.5 0 0 0 1.5 1.4h6.4a1.5 1.5 0 0 0 1.5-1.4L17.5 7" />
      <path d="M10.5 11v6M13.5 11v6" />
    </>
  ),
};

/** A single glyph. `size` is the rendered box; the art is on a 24 grid. */
export function Icon({ name, size = 18 }: { name: IconName; size?: number }) {
  return (
    <svg
      className="icon"
      width={size}
      height={size}
      // Grown with the interface's size (`--ui-scale`, styles.css).
      style={{ "--icon": `${size}px` } as React.CSSProperties}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.6}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
    >
      {PATHS[name]}
    </svg>
  );
}
