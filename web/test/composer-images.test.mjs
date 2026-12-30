import test from 'node:test';
import assert from 'node:assert/strict';
import {
  IMAGE_MIME_TYPES,
  MAX_IMAGE_FILE_BYTES,
  MAX_IMAGES_PER_MESSAGE,
  MAX_MESSAGE_BYTES,
  normalizeImageMime,
  isSupportedImageMime,
  imageMimeFromName,
  alignImageDataUrlMime,
  sanitizeImageAlt,
  parseImageDataUrl,
  imageMarkdown,
  validateImageFileMeta,
  admitPendingImages,
  removePendingImage,
  composeMessageWithImages,
  describeImageRejection,
} from '../dist/lib/composer-images.js';

function imageDataUrl(mime, bytes) {
  return `data:${mime};base64,${Buffer.alloc(bytes, 0x41).toString('base64')}`;
}

function candidate(id, name, mime, bytes) {
  return { id, name, mime, size: bytes, dataUrl: imageDataUrl(mime, bytes) };
}

test('supported image MIME allowlist is raster-only and normalizes jpg', () => {
  assert.deepEqual([...IMAGE_MIME_TYPES], ['image/png', 'image/jpeg', 'image/webp', 'image/gif']);
  assert.equal(normalizeImageMime('image/jpg'), 'image/jpeg');
  assert.equal(normalizeImageMime('IMAGE/PNG'), 'image/png');
  assert.equal(normalizeImageMime('image/svg+xml'), '');
  assert.equal(normalizeImageMime('text/html'), '');
  assert.ok(isSupportedImageMime('image/webp'));
  assert.ok(!isSupportedImageMime('image/svg+xml'));
  assert.equal(imageMimeFromName('shot.PNG'), 'image/png');
  assert.equal(imageMimeFromName('shot.jpeg'), 'image/jpeg');
  assert.equal(imageMimeFromName('notes.txt'), '');
});

test('alt text strips paths, brackets, quotes, and falls back to image', () => {
  assert.equal(sanitizeImageAlt('/tmp/dir/shot [1] (a).png'), 'shot 1 a .png');
  assert.equal(sanitizeImageAlt('a"b\nc.png'), 'a b c.png');
  assert.equal(sanitizeImageAlt(''), 'image');
  assert.ok(sanitizeImageAlt('x'.repeat(200)).length <= 80);
});

test('parseImageDataUrl accepts only strict base64 raster data URLs', () => {
  const url = imageDataUrl('image/png', 8);
  assert.deepEqual(parseImageDataUrl(url), { mime: 'image/png', bytes: 8 });
  assert.equal(parseImageDataUrl('data:image/svg+xml;base64,PHN2Zz4='), null);
  assert.equal(parseImageDataUrl('data:text/html;base64,PHNjcmlwdD4='), null);
  assert.equal(parseImageDataUrl('data:image/png;base64,abc'), null);
  assert.equal(parseImageDataUrl('data:image/png;base64,***'), null);
  assert.equal(parseImageDataUrl('https://example.com/a.png'), null);
  assert.equal(parseImageDataUrl('data:image/png;base64,AAAA")><img src=x'), null);
  assert.equal(imageMarkdown('shot.png', url), `![shot.png](${url})`);
  assert.equal(imageMarkdown('shot.png', 'data:image/svg+xml;base64,PHN2Zz4='), '');
});

test('file metadata admission rejects empty, oversize, and unsupported files', () => {
  assert.deepEqual(validateImageFileMeta({ name: 'a.png', mime: 'image/png', size: 12 }), { ok: true, mime: 'image/png' });
  assert.deepEqual(validateImageFileMeta({ name: 'a.jpg', mime: '', size: 12 }), { ok: true, mime: 'image/jpeg' });
  assert.deepEqual(validateImageFileMeta({ name: 'a.png', mime: 'image/png', size: 0 }), { ok: false, reason: 'empty' });
  assert.deepEqual(validateImageFileMeta({ name: 'a.png', mime: 'image/png', size: MAX_IMAGE_FILE_BYTES + 1 }), { ok: false, reason: 'too-large' });
  assert.deepEqual(validateImageFileMeta({ name: 'a.svg', mime: 'image/svg+xml', size: 12 }), { ok: false, reason: 'unsupported' });
  assert.deepEqual(validateImageFileMeta({ name: 'a.txt', mime: 'text/plain', size: 12 }), { ok: false, reason: 'unsupported' });
});

test('admitPendingImages enforces count, size, MIME, data integrity, and the message byte cap', () => {
  const ok = admitPendingImages([], [candidate('i1', 'a.png', 'image/png', 16)], 'hello');
  assert.equal(ok.rejected.length, 0);
  assert.equal(ok.pending.length, 1);
  assert.equal(ok.pending[0].name, 'a.png');
  assert.equal(ok.pending[0].mime, 'image/png');

  // Unsupported and oversize candidates never enter pending.
  const bad = admitPendingImages([], [
    candidate('u1', 'x.svg', 'image/svg+xml', 16),
    { id: 't1', name: 'big.png', mime: 'image/png', size: MAX_IMAGE_FILE_BYTES + 1, dataUrl: imageDataUrl('image/png', 16) },
    { id: 'd1', name: 'mismatch.png', mime: 'image/png', size: 99, dataUrl: imageDataUrl('image/png', 16) },
  ]);
  assert.equal(bad.pending.length, 0);
  assert.deepEqual(bad.rejected.map((r) => r.reason), ['unsupported', 'too-large', 'bad-data']);

  // Count cap: four tiny images fit, the fifth is rejected.
  const tiny = Array.from({ length: MAX_IMAGES_PER_MESSAGE }, (_, i) => candidate(`s${i}`, `s${i}.png`, 'image/png', 8));
  const filled = admitPendingImages([], tiny);
  assert.equal(filled.pending.length, MAX_IMAGES_PER_MESSAGE);
  const overCount = admitPendingImages(filled.pending, [candidate('s9', 's9.png', 'image/png', 8)]);
  assert.equal(overCount.pending.length, MAX_IMAGES_PER_MESSAGE);
  assert.deepEqual(overCount.rejected.map((r) => r.reason), ['limit']);

  // Message byte cap: three max-size images exceed 2 MiB composed, the third is rejected.
  const large = candidate('l1', 'l1.png', 'image/png', MAX_IMAGE_FILE_BYTES);
  const large2 = candidate('l2', 'l2.png', 'image/png', MAX_IMAGE_FILE_BYTES);
  const large3 = candidate('l3', 'l3.png', 'image/png', MAX_IMAGE_FILE_BYTES);
  const overBytes = admitPendingImages([], [large, large2, large3], '');
  assert.equal(overBytes.pending.length, 2);
  assert.deepEqual(overBytes.rejected.map((r) => r.reason), ['message-limit']);
  const composed = composeMessageWithImages('', overBytes.pending);
  assert.ok(Buffer.byteLength(composed) <= MAX_MESSAGE_BYTES);
});

test('empty-MIME and image/jpg files are admitted after the data-URL prefix is aligned', () => {
  const b64 = Buffer.alloc(8, 0x41).toString('base64');
  // OS drag-drop that omits file.type: meta falls back to the filename, but
  // FileReader emits data:application/octet-stream;base64,...
  const octet = `data:application/octet-stream;base64,${b64}`;
  const meta = validateImageFileMeta({ name: 'shot.png', mime: '', size: 8 });
  assert.deepEqual(meta, { ok: true, mime: 'image/png' });
  const aligned = alignImageDataUrlMime(octet, meta.mime);
  assert.equal(aligned, `data:image/png;base64,${b64}`);
  const admitted = admitPendingImages([], [{ id: 'i1', name: 'shot.png', mime: meta.mime, size: 8, dataUrl: aligned }]);
  assert.equal(admitted.pending.length, 1);
  assert.equal(admitted.pending[0].mime, 'image/png');
  assert.equal(admitted.rejected.length, 0);

  // image/jpg normalizes to image/jpeg; FileReader emits data:image/jpg;base64,...
  const jpgMeta = validateImageFileMeta({ name: 'shot.jpg', mime: 'image/jpg', size: 8 });
  assert.deepEqual(jpgMeta, { ok: true, mime: 'image/jpeg' });
  const jpgAligned = alignImageDataUrlMime(`data:image/jpg;base64,${b64}`, jpgMeta.mime);
  assert.equal(jpgAligned, `data:image/jpeg;base64,${b64}`);
  const jpgAdmitted = admitPendingImages([], [{ id: 'i2', name: 'shot.jpg', mime: jpgMeta.mime, size: 8, dataUrl: jpgAligned }]);
  assert.equal(jpgAdmitted.pending.length, 1);
  assert.equal(jpgAdmitted.pending[0].mime, 'image/jpeg');
  assert.equal(alignImageDataUrlMime(`data:image/png;base64,${b64}`, 'image/svg+xml'), '');
});

test('admission counts block separators so the composed body never exceeds MAX_MESSAGE_BYTES', () => {
  // Four 393000-byte images fit the per-image cap and fit the old raw sum once
  // the block separators are ignored, but the exact composed body is over 2 MiB.
  const imgs = Array.from({ length: MAX_IMAGES_PER_MESSAGE }, (_, i) =>
    candidate(`b${i}`, `b${i}.png`, 'image/png', 393000));
  const text = 'a'.repeat(1017);
  const admission = admitPendingImages([], imgs, text);
  const composedBytes = Buffer.byteLength(composeMessageWithImages(text, admission.pending));
  assert.ok(composedBytes <= MAX_MESSAGE_BYTES);
  assert.ok(admission.pending.length < MAX_IMAGES_PER_MESSAGE);
  assert.ok(admission.rejected.some((r) => r.reason === 'message-limit'));
});

test('composeMessageWithImages appends image blocks after the typed text and keeps history clean', () => {
  const img = candidate('i1', 'shot.png', 'image/png', 8);
  const composed = composeMessageWithImages('  looks good  \n', [img]);
  assert.ok(composed.startsWith('  looks good\n\n![shot.png](data:image/png;base64,'));
  assert.equal(composeMessageWithImages('plain text', []), 'plain text');
  assert.equal(composeMessageWithImages('', [img]), `![shot.png](${img.dataUrl})`);
  const removal = removePendingImage([img, candidate('i2', 'b.png', 'image/png', 8)], 'i1');
  assert.deepEqual(removal.map((x) => x.id), ['i2']);
  assert.equal(removePendingImage([img], 'missing').length, 1);
});

test('describeImageRejection gives actionable English reasons', () => {
  assert.match(describeImageRejection({ name: 'x.svg', reason: 'unsupported' }), /only PNG, JPEG, WebP, or GIF/);
  assert.match(describeImageRejection({ name: 'big.png', reason: 'too-large' }), /512 KB image limit/);
  assert.match(describeImageRejection({ name: 'a.png', reason: 'limit' }), /at most 4 images/);
  assert.match(describeImageRejection({ name: 'a.png', reason: 'message-limit' }), /2 MiB send limit/);
  assert.match(describeImageRejection({ name: 'a.png', reason: 'bad-data' }), /could not be read/);
});
