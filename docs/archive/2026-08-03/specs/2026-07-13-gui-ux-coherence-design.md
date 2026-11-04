# Claw GUI UX Coherence Design

## Objective

Improve the desktop GUI without introducing a second runtime, policy, or interaction state machine. The GUI must reuse the existing Tauri commands, Zustand store, Tailwind tokens, Lucide icon set, and the TUI's proven confirmation semantics.

## Visual thesis

A restrained, dark-first developer command center: calm surfaces, dense but readable information, one blue-violet accent, and motion used only to clarify state changes.

## Content plan

- Navigation: one authoritative panel order and shortcut map.
- Workspace: the active operational panel remains the dominant surface.
- Chat: messages, model selection, suggestions, status, and composer form one continuous workflow.
- Feedback: destructive confirmation, loading, success, failure, empty, and disabled states are explicit.

## Interaction thesis

- Panel changes and sidebar resizing use the existing short CSS transitions.
- New messages and menus use restrained fade/slide motion already defined in Tailwind.
- `prefers-reduced-motion` disables non-essential animation and smooth scrolling.

## Architecture

The runtime and Tauri command boundary remain unchanged. A single GUI navigation metadata module supplies both the sidebar and keyboard hook, preventing shortcut drift. Chat feedback stays local to the existing store and panel; it does not duplicate `ExecutionKernel`, `PolicyGate`, or the TUI confirmation state machine.

## First implementation slice

1. Activate the existing keyboard hook and align shortcuts 1-9 with the sidebar.
2. Make the sidebar and chat usable at narrow desktop-window widths through CSS-only responsive behavior.
3. Make empty-state suggestions functional and remove attachment/stop affordances that have no implementation.
4. Confirm chat clearing with the installed Tauri dialog plugin and announce the result accessibly.
5. Add labels, focus visibility, 44px targets, dialog/listbox semantics, Escape handling, and reduced-motion support.
6. Render send failures as system feedback rather than ordinary assistant output.

## Non-goals

- No new component library, animation dependency, router, or state machine.
- No change to robot control, tool policy, transport, or runtime dispatch.
- No speculative attachment or cancellation implementation.
- No broad visual rewrite of every secondary panel in this slice.

## Verification

- Focused RED/GREEN component and store tests for each changed behavior.
- `npm test -- --run`, `npm run typecheck`, `npm run lint`, and `npm run build`.
- Visual checks at narrow, medium, and desktop widths in both themes, including keyboard-only and reduced-motion behavior.
- Existing Rust/TUI gates remain authoritative if a shared Rust boundary is touched; this slice is expected to remain frontend-only.
