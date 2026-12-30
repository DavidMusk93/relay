/**
 * Formal TLA+ (tla-ts) model of the Relay composer image attachment policy
 * (web/src/lib/composer-images.ts + web/src/app.ts).
 *
 * The composer keeps pending images separate from the typed draft, admits
 * images only when their MIME type is a safe raster type, the per-image raw
 * size stays under the limit, the pending count stays under 4, and the
 * composed message (typed text + image Markdown data URLs) stays under the
 * 2 MiB send cap. Sending clears pending attachments; an oversize message is
 * blocked and keeps its content instead of being silently stripped.
 *
 * Invariants verified:
 *   - invBoundedCount:          pending images never exceed MAX_IMAGES
 *   - invBoundedAdmittedBytes:  admitted text + images never exceed MAX_MESSAGE_KB
 *   - invHugeTextKeepsNoImages: oversize typed text is modelled without images
 *   - invSentClearsPending:     a successful send clears text and images
 *   - invSentHadContent:        an empty composer never sends
 *   - invBlockedKeepsContent:   an oversize send is blocked and keeps content
 *   - invNoNegativePending:     remove never drives counters below zero
 *
 * Run:
 *   tla web/spec/composer_images.ts
 */

const MAX_IMAGES = 4;
const MAX_MESSAGE_KB = 2048;
const SMALL_IMAGE_KB = 100;
const LARGE_IMAGE_KB = 700;
const HUGE_TEXT_KB = 3000;

let smallImages = 0;
let largeImages = 0;
let textKb = 0;               // 0 = empty, 1 = normal text, HUGE_TEXT_KB = oversize text
let phase = "idle";           // "idle" | "sent" | "blocked"
let sentNonEmpty = true;      // sticky witness that send() only runs on non-empty input

function count(): number {
  return smallImages + largeImages;
}

function messageKb(): number {
  return smallImages * SMALL_IMAGE_KB + largeImages * LARGE_IMAGE_KB + textKb;
}

function admit(imageKb: number): void {
  if (textKb === HUGE_TEXT_KB) return;
  if (count() >= MAX_IMAGES) return;
  if (messageKb() + imageKb > MAX_MESSAGE_KB) return;
  if (imageKb === SMALL_IMAGE_KB) smallImages = smallImages + 1;
  else largeImages = largeImages + 1;
}

// --- Actions ---

export function typeText() {
  phase = "idle";
  if (textKb !== 0) return;
  textKb = 1;
}

export function typeHugeText() {
  phase = "idle";
  if (textKb !== 0 || count() !== 0) return;
  textKb = HUGE_TEXT_KB;
}

export function attachSmallImage() {
  phase = "idle";
  admit(SMALL_IMAGE_KB);
}

export function attachLargeImage() {
  phase = "idle";
  admit(LARGE_IMAGE_KB);
}

export function removeSmallImage() {
  phase = "idle";
  if (smallImages <= 0) return;
  smallImages = smallImages - 1;
}

export function removeLargeImage() {
  phase = "idle";
  if (largeImages <= 0) return;
  largeImages = largeImages - 1;
}

export function sendMessage() {
  if (textKb === 0 && count() === 0) return;
  if (messageKb() > MAX_MESSAGE_KB) {
    phase = "blocked";
    sentNonEmpty = textKb !== 0 || count() !== 0;
    return;
  }
  phase = "sent";
  sentNonEmpty = textKb !== 0 || count() !== 0;
  smallImages = 0;
  largeImages = 0;
  textKb = 0;
}

// --- Safety Invariants ---

/** Pending image count stays within the UI cap. */
export function invBoundedCount(): boolean {
  return count() <= MAX_IMAGES;
}

/** Admitted content stays under the 2 MiB message cap (oversize typed text is the blocked exception). */
export function invBoundedAdmittedBytes(): boolean {
  return messageKb() <= MAX_MESSAGE_KB || textKb === HUGE_TEXT_KB;
}

/** Oversize typed text is only modelled alone so images cannot ride an over-budget draft. */
export function invHugeTextKeepsNoImages(): boolean {
  if (textKb === HUGE_TEXT_KB) return count() === 0;
  return true;
}

/** A successful send clears pending text and images. */
export function invSentClearsPending(): boolean {
  if (phase === "sent") {
    return smallImages === 0 && largeImages === 0 && textKb === 0;
  }
  return true;
}

/** The send action never succeeds on empty input. */
export function invSentHadContent(): boolean {
  if (phase === "sent") return sentNonEmpty;
  return true;
}

/** An over-budget send is blocked and keeps the draft/attachments intact. */
export function invBlockedKeepsContent(): boolean {
  if (phase === "blocked") {
    return messageKb() > MAX_MESSAGE_KB && (textKb !== 0 || count() !== 0);
  }
  return true;
}

/** Removal never produces negative counters. */
export function invNoNegativePending(): boolean {
  return smallImages >= 0 && largeImages >= 0 && textKb >= 0;
}
