/** A picture in a form the engine reads.
 *
 * The engine reads PNG, JPEG and TIFF itself, with their colour
 * profiles (and a TIFF's 16 bits, and its CMYK); a Photoshop file, a
 * PDF and a camera's raw file never come through here. Anything else a
 * browser can show — WebP, GIF, BMP, AVIF, HEIC where the system has a
 * decoder for it — the browser
 * draws and hands over as a PNG: every webview already carries those
 * decoders, and a WebP decoder in the engine would be six times the
 * weight of the WebP *encoder* it does carry for exporting one.
 */

const isPng = (b: Uint8Array) =>
  b.length > 8 && b[0] === 0x89 && b[1] === 0x50 && b[2] === 0x4e && b[3] === 0x47;
const isJpeg = (b: Uint8Array) => b.length > 3 && b[0] === 0xff && b[1] === 0xd8 && b[2] === 0xff;
const isTiff = (b: Uint8Array) =>
  b.length > 4 &&
  ((b[0] === 0x49 && b[1] === 0x49 && b[2] === 0x2a && b[3] === 0) ||
    (b[0] === 0x4d && b[1] === 0x4d && b[2] === 0 && b[3] === 0x2a));

/** The bytes as they are when the engine reads them, else a PNG of what
 * the browser draws of them. Decided by what the bytes are rather than
 * what the file is called. A picture the browser cannot draw either
 * comes back as it was, so the engine's own refusal is what is said. */
/** As many pixels as the engine holds in one picture (`MAX_PICTURE_PIXELS`
 * in core/codecs). */
const PICTURE_MOST = 150_000_000;

export async function enginePicture(bytes: Uint8Array, type: string): Promise<Uint8Array> {
  if (isPng(bytes) || isJpeg(bytes) || isTiff(bytes)) return bytes;
  let bitmap: ImageBitmap;
  try {
    bitmap = await createImageBitmap(new Blob([bytes as BlobPart], { type }), {
      premultiplyAlpha: "none",
    });
  } catch {
    return bytes;
  }
  // Too large, said in numbers as the engine says it of a PNG: handed on
  // as it was, a GIF or a BMP the canvas would not encode was called
  // damaged, by an engine that has no reader for either.
  if (bitmap.width * bitmap.height > PICTURE_MOST) {
    const [w, h] = [bitmap.width, bitmap.height];
    bitmap.close();
    throw new Error(
      `the picture is ${w} × ${h} — ${Math.round((w * h) / 1_000_000)} megapixels, more than the ${PICTURE_MOST / 1_000_000} the editor can hold`,
    );
  }
  try {
    const canvas = document.createElement("canvas");
    canvas.width = bitmap.width;
    canvas.height = bitmap.height;
    const ctx = canvas.getContext("2d");
    if (!ctx) return bytes;
    ctx.drawImage(bitmap, 0, 0);
    bitmap.close();
    const png = await new Promise<Blob | null>((done) => canvas.toBlob(done, "image/png"));
    return png ? new Uint8Array(await png.arrayBuffer()) : bytes;
  } catch {
    return bytes;
  }
}
