/**
 * Formal TLA+ (tla-ts) model of Relay FE lazy agent execution output rendering
 * (`web/src/app.ts` `runPanelVisible` / `syncVisibleRunPanels` / `patchRuns`
 * and `web/src/lib/view.ts` `shouldRenderRunOutput`).
 *
 * Guarantees checked:
 *   1. While the tab is hidden or a result reader/diff overlay occludes the
 *      feed, hydrated/deferred output state never changes
 *      (`invSuspendedStateFrozen`).
 *   2. In the active state, hydrated execution output belongs only to a panel
 *      inside the viewport; leaving the viewport clears it
 *      (`invHydratedOnlyWhenVisible`).
 *   3. Deferred output is never simultaneously hydrated, and a poll of an
 *      offscreen panel marks it deferred without rendering events
 *      (`invDeferredNotHydrated`).
 *   4. A visible active panel is hydrated after a poll or visibility sync
 *      (`invActiveVisibleHydrated`).
 *
 * Run:
 *   tla web/spec/lazy_run_output.ts
 */

let visible = true;     // panel intersects the feed viewport (+ prefetch margin)
let hidden = false;     // document.hidden (background tab)
let occluded = false;   // result reader (doc/diff overlay) covers the feed
let hydrated = true;    // event rows mounted in .run-body (visible panel renders first)
let deferred = false;   // panel received new output while not rendered
let atSuspendHydrated = false;
let atSuspendDeferred = false;

function suspended(): boolean {
  return hidden || occluded;
}

function snapshotOnSuspend(): void {
  atSuspendHydrated = hydrated;
  atSuspendDeferred = deferred;
}

function syncVisible(): void {
  if (suspended()) return;
  if (visible) {
    hydrated = true;
    deferred = false;
  } else if (hydrated) {
    hydrated = false;
    deferred = true;
  }
}

// --- Actions mirroring the FE observer/poll gate ---

export function pollNewOutput(): void {
  if (suspended()) {
    // patchRuns returns before touching the DOM while suspended.
    return;
  }
  if (!visible) {
    // Offscreen live panel: record deferred trace, render nothing.
    deferred = true;
    return;
  }
  hydrated = true;
  deferred = false;
}

export function scrollIntoView(): void {
  visible = true;
  syncVisible();
}

export function scrollAway(): void {
  visible = false;
  syncVisible();
}

export function openReader(): void {
  if (!suspended()) snapshotOnSuspend();
  occluded = true;
}

export function closeReader(): void {
  occluded = false;
  syncVisible();
}

export function hideTab(): void {
  if (!suspended()) snapshotOnSuspend();
  hidden = true;
}

export function showTab(): void {
  hidden = false;
  syncVisible();
}

// --- Invariants ---

export function invSuspendedStateFrozen(): boolean {
  if (!suspended()) return true;
  return hydrated === atSuspendHydrated && deferred === atSuspendDeferred;
}

export function invHydratedOnlyWhenVisible(): boolean {
  return suspended() || !hydrated || visible;
}

export function invDeferredNotHydrated(): boolean {
  return !(deferred && hydrated);
}

export function invActiveVisibleHydrated(): boolean {
  return suspended() || !visible || hydrated;
}
