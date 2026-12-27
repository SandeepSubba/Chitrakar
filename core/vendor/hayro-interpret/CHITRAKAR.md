# hayro-interpret, with a few lines changed

This is [hayro-interpret](https://github.com/LaurenzV/hayro) 0.8.0 as
published on crates.io (Apache-2.0 or MIT, both here; the fonts in
`assets/` are Foxit's under the BSD licence beside them), without its
examples. The PDF reader (`core/pdfin`) reads files through it, and the
workspace's `[patch.crates-io]` puts this copy in its place. Each change is
marked "Chitrakar" where it is made:

- an annotation whose appearance is scaled and does not start at the origin
  lands in its rectangle (`src/interpret/mod.rs`);
- a transparency group neither isolated nor a knockout, laid down as it is,
  is drawn where it stands, so a highlight set to multiply no longer hides
  the words under it (`src/x_object/form.rs`);
- `sh` paints no background (`src/interpret/mod.rs`);
- a soft mask whose group names no colour space is a mask all the same
  (`src/x_object/soft_mask.rs`);
- a spot colour whose function gives more values than its space takes, or
  fewer, is a colour all the same (`src/color/mod.rs`, `with_as_many`);
- a gradient or a tile is as opaque as the state says when it is painted, a
  stroke's by `CA`, and a tile by its opacity at all (`src/pattern.rs`,
  `src/context.rs`), and a stencil fades with what paints it once
  (`src/x_object/image.rs`);
- a TrueType font flagged symbolic that has an `/Encoding` is read by it
  (`src/font/true_type.rs`);
- a colour profile whose table counts past four bytes is refused before it is
  read (`src/color/icc.rs`).

Once a published version has these, take this folder and the patch out.
