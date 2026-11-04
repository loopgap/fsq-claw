# Claw GUI UX Coherence Implementation Plan

**Goal:** Make the existing Claw desktop GUI coherent, responsive, keyboard-accessible, and truthful without changing runtime control semantics.
**Architecture:** Keep Tauri commands and the Zustand store as the only backend/UI boundary. Add one shared navigation metadata source, then make surgical changes to existing sidebar and chat components using current Tailwind tokens and Lucide icons.
**Tech Stack:** React 18, TypeScript, Zustand, Tauri 2, Tailwind CSS 3, Vitest, Testing Library.

### Task 1: Single-source navigation and keyboard activation

**Files:**
- Create: `crates/claw-gui/src/navigation.ts`
- Modify: `crates/claw-gui/src/components/sidebar/Sidebar.tsx`
- Modify: `crates/claw-gui/src/hooks/useKeyboard.ts`
- Modify: `crates/claw-gui/src/App.tsx`
- Modify: `crates/claw-gui/src/__tests__/components.test.tsx`

- [ ] Write a component test that dispatches `Ctrl+9` and expects Settings to render.
- [ ] Run `npm test -- --run src/__tests__/components.test.tsx`; expect failure because `useKeyboard` is not mounted and mappings stop at 5.
- [ ] Add `NAV_ITEMS` containing the existing nine panel IDs, labels, icons, and generated `⌘1`-`⌘9` labels. Consume it in both the sidebar and keyboard hook, and call `useKeyboard()` from `App`.
- [ ] Re-run the focused test; expect it to pass.

### Task 2: Truthful chat controls and accessible feedback

**Files:**
- Modify: `crates/claw-gui/src/components/chat/ChatPanel.tsx`
- Modify: `crates/claw-gui/src/components/chat/ChatInput.tsx`
- Modify: `crates/claw-gui/src/store/appStore.ts`
- Modify: `crates/claw-gui/src/__tests__/components.test.tsx`
- Modify: `crates/claw-gui/src/__tests__/store.test.ts`

- [ ] Write failing tests proving a suggestion sends its text, clear requires native confirmation, and `clearChat` reports success/failure.
- [ ] Run the focused tests; expect suggestion/confirmation assertions to fail and `clearChat` to return `undefined`.
- [ ] Pass `sendMessage` into `EmptyState`, call it from suggestion buttons, make `clearChat` return `boolean`, and use the installed Tauri dialog `confirm` before destructive clearing.
- [ ] Remove the inactive attachment control and replace the misleading stop icon with a labelled loading/send state.
- [ ] Add a polite live region for clear status and re-run focused tests; expect them to pass.

### Task 3: Model menu and message accessibility

**Files:**
- Modify: `crates/claw-gui/src/components/chat/ChatPanel.tsx`
- Modify: `crates/claw-gui/src/components/chat/ModelSelector.tsx`
- Modify: `crates/claw-gui/src/components/chat/MessageBubble.tsx`
- Modify: `crates/claw-gui/src/store/appStore.ts`
- Modify: `crates/claw-gui/src/__tests__/components.test.tsx`

- [ ] Write failing tests for model-button expanded state, Escape dismissal, focus return, and system-labelled send errors.
- [ ] Run the focused tests and confirm failures are caused by missing semantics and behavior.
- [ ] Add `aria-expanded`, listbox/option semantics, initial focus, Escape handling, focus return, visible keyboard focus, and labelled copy controls.
- [ ] Store failed sends with role `system`; render the role with explicit system styling and text.
- [ ] Re-run focused tests; expect them to pass.

### Task 4: Responsive and reduced-motion foundations

**Files:**
- Modify: `crates/claw-gui/src/App.tsx`
- Modify: `crates/claw-gui/src/components/sidebar/Sidebar.tsx`
- Modify: `crates/claw-gui/src/components/chat/ChatPanel.tsx`
- Modify: `crates/claw-gui/src/components/chat/ChatInput.tsx`
- Modify: `crates/claw-gui/src/styles/globals.css`

- [ ] Add stable responsive classes: a fixed narrow rail below `md`, `min-w-0` workspace containment, compact mobile padding, and one-column suggestions below `sm`.
- [ ] Add global `focus-visible` styling and a reduced-motion media query that disables non-essential animation and smooth scrolling.
- [ ] Run `npm run typecheck` and `npm run lint`; expect zero errors and warnings.

### Task 5: Full verification

**Files:**
- Verify only; no planned production edits.

- [ ] Run `npm test -- --run`; expect all GUI tests to pass.
- [ ] Run `npm run typecheck`; expect exit code 0.
- [ ] Run `npm run lint`; expect exit code 0.
- [ ] Run `npm run build`; expect a successful Vite production build.
- [ ] Launch the GUI or Vite surface and inspect narrow, medium, and desktop widths, both themes, keyboard focus, Escape behavior, and reduced motion. Record any remaining issue instead of claiming completion.

## Self-review

- Spec coverage: every approved first-slice requirement maps to Tasks 1-5.
- Placeholder scan: no deferred implementation placeholders are present.
- Type consistency: `PanelId`, `NAV_ITEMS`, store action returns, and component props remain explicit TypeScript contracts.
