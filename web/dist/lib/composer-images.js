// Pure composer image-attachment rules shared by the browser shell and node
// tests. The composer keeps pending images out of the textarea until send time:
// each image becomes a Markdown data-URL image block appended to the typed
// message, so the existing feed renderer and lightbox show it without a second
// storage service. No DOM access here.
import { utf8Bytes } from './text.js?v=6600c36b';
export const IMAGE_MIME_TYPES = ['image/png', 'image/jpeg', 'image/webp', 'image/gif'];
export const MAX_IMAGE_FILE_BYTES = 512 * 1024;
export const MAX_IMAGES_PER_MESSAGE = 4;
export const MAX_MESSAGE_BYTES = 2 * 1024 * 1024;
// Strict allowlist: raster types only (no SVG/HTML), standard base64 payload.
const DATA_IMAGE_RE = /^data:(image\/(?:png|jpeg|webp|gif));base64,([A-Za-z0-9+/]+={0,2})$/;
export function normalizeImageMime(mime) {
    const m = String(mime ?? '').trim().toLowerCase();
    if (m === 'image/jpg')
        return 'image/jpeg';
    return IMAGE_MIME_TYPES.includes(m) ? m : '';
}
export function isSupportedImageMime(mime) {
    return !!normalizeImageMime(mime);
}
/** Fallback MIME from an image filename (OS drag-and-drop sometimes omits type). */
export function imageMimeFromName(name) {
    const ext = String(name ?? '').toLowerCase().match(/\.([a-z0-9]+)$/)?.[1] || '';
    if (ext === 'png')
        return 'image/png';
    if (ext === 'jpg' || ext === 'jpeg')
        return 'image/jpeg';
    if (ext === 'webp')
        return 'image/webp';
    if (ext === 'gif')
        return 'image/gif';
    return '';
}
/** Filename-safe alt text: no path, brackets, quotes, control chars, or newlines. */
export function sanitizeImageAlt(name) {
    const base = String(name ?? '').replace(/\\/g, '/').split('/').pop() || '';
    const clean = base
        .replace(/[\[\]()<>"\r\n\t]+/g, ' ')
        .replace(/[^\w.\- ]+/g, '')
        .replace(/\s+/g, ' ')
        .trim();
    return (clean || 'image').slice(0, 80);
}
export function parseImageDataUrl(url) {
    const s = String(url ?? '');
    const m = DATA_IMAGE_RE.exec(s);
    if (!m)
        return null;
    const b64 = m[2];
    if (b64.length % 4 !== 0)
        return null;
    const pad = b64.endsWith('==') ? 2 : b64.endsWith('=') ? 1 : 0;
    const bytes = (b64.length * 3) / 4 - pad;
    if (!Number.isInteger(bytes) || bytes <= 0)
        return null;
    return { mime: m[1], bytes };
}
export function imageMarkdown(name, dataUrl) {
    if (!parseImageDataUrl(dataUrl))
        return '';
    return `![${sanitizeImageAlt(name)}](${String(dataUrl)})`;
}
/**
 * FileReader emits the Blob's own media type (`application/octet-stream` when
 * the OS omits it, or `image/jpg`). Rewrite the data-URL prefix to the admitted
 * MIME so admission compares like for like; invalid input passes through and is
 * rejected by parseImageDataUrl.
 */
export function alignImageDataUrlMime(dataUrl, mime) {
    const target = normalizeImageMime(mime);
    const s = String(dataUrl ?? '');
    if (!target)
        return '';
    return s.replace(/^data:[^,]*;base64,/, `data:${target};base64,`);
}
export function validateImageFileMeta(file) {
    const mime = normalizeImageMime(file.mime) || imageMimeFromName(file.name);
    if (!mime)
        return { ok: false, reason: 'unsupported' };
    const size = Number(file.size);
    if (!Number.isFinite(size) || size <= 0)
        return { ok: false, reason: 'empty' };
    if (size > MAX_IMAGE_FILE_BYTES)
        return { ok: false, reason: 'too-large' };
    return { ok: true, mime };
}
/**
 * Admit candidates onto the pending list while enforcing MIME/size/count and
 * the composed-message byte cap. Rejected candidates leave the list untouched
 * and carry a machine reason for the caller's message.
 */
export function admitPendingImages(existing, candidates, typedText = '') {
    const pending = Array.isArray(existing) ? [...existing] : [];
    const rejected = [];
    for (const cand of Array.isArray(candidates) ? candidates : []) {
        const name = String(cand?.name ?? 'image');
        const meta = validateImageFileMeta({ name, mime: cand?.mime, size: cand?.size });
        if (!meta.ok) {
            rejected.push({ name, reason: meta.reason || 'bad-data' });
            continue;
        }
        const parsed = parseImageDataUrl(cand?.dataUrl);
        const declared = Number(cand?.size);
        if (!parsed || parsed.mime !== meta.mime || parsed.bytes !== declared) {
            rejected.push({ name, reason: 'bad-data' });
            continue;
        }
        if (pending.length >= MAX_IMAGES_PER_MESSAGE) {
            rejected.push({ name, reason: 'limit' });
            continue;
        }
        const alt = sanitizeImageAlt(name);
        const next = {
            id: String(cand?.id || `img-${pending.length + 1}-${parsed.bytes}`),
            name: alt,
            mime: meta.mime || '',
            size: parsed.bytes,
            dataUrl: String(cand.dataUrl),
        };
        // Judge the exact composed body (text + block separators) that send() enforces.
        const composedBytes = utf8Bytes(composeMessageWithImages(typedText, [...pending, next]));
        if (composedBytes > MAX_MESSAGE_BYTES) {
            rejected.push({ name, reason: 'message-limit' });
            continue;
        }
        pending.push(next);
    }
    return { pending, rejected };
}
export function removePendingImage(pending, id) {
    return (Array.isArray(pending) ? pending : []).filter((img) => img.id !== id);
}
/** Final message body: typed text first, then each image as its own Markdown block. */
export function composeMessageWithImages(text, images) {
    const raw = String(text ?? '');
    const blocks = (Array.isArray(images) ? images : [])
        .map((img) => imageMarkdown(img.name, img.dataUrl))
        .filter(Boolean);
    if (!blocks.length)
        return raw;
    const base = raw.replace(/\s+$/, '');
    return base ? `${base}\n\n${blocks.join('\n\n')}` : blocks.join('\n\n');
}
export function describeImageRejection(rejection) {
    const name = oneLineName(rejection?.name);
    switch (rejection?.reason) {
        case 'unsupported':
            return `${name}: only PNG, JPEG, WebP, or GIF images are supported`;
        case 'too-large':
            return `${name}: exceeds the ${Math.round(MAX_IMAGE_FILE_BYTES / 1024)} KB image limit`;
        case 'empty':
            return `${name}: empty image file`;
        case 'limit':
            return `${name}: at most ${MAX_IMAGES_PER_MESSAGE} images per message`;
        case 'message-limit':
            return `${name}: message would exceed the 2 MiB send limit`;
        case 'bad-data':
            return `${name}: image data could not be read`;
        default:
            return `${name}: image was not attached`;
    }
}
function oneLineName(name) {
    const s = String(name ?? 'image').replace(/\s+/g, ' ').trim();
    return (s || 'image').slice(0, 80);
}
