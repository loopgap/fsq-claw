# UI/UX Scorecard and Iteration Loop

This is the current, governance-required operating rubric for the React/Tauri interface. It is a measurement contract, not a claim about a historical report. The executable check is `python -B scripts/quality-native-gates.py --gate ui-ux-score`, and the quality runner records its output with the same HEAD, dirty state, lockfile hashes and toolchain as the other gates. The scorecard is diagnostic; it never replaces the hard quality gate.

## Score dimensions

The script evaluates 13 checks with raw weights totaling 120, then normalizes the passed weight to a 0–100 score. The table below mirrors those executable checks; the default configured minimum is 90.

| Check group | Executable checks | Raw weight |
|---|---|---:|
| Accessibility | Skip-link/main target; route-focus transfer; navigation labels and controls | 30 |
| Responsive layout | Mobile drawer plus desktop sidebar | 15 |
| Interaction | Escape route and editing guard | 10 |
| Motion and touch | Reduced motion/touch action; nonlinear motion tokens; layout-animation discipline | 30 |
| State feedback | Loading/ready/empty/error/unavailable projection status model | 10 |
| Runtime connection | Canonical event/snapshot bridge and regression tests | 10 |
| Resilience | Error boundary and Suspense/lazy-panel boundary | 5 |
| Layout safety | Constrained horizontal layout and scroll ownership | 5 |
| Touch targets | Repeated 44px minimum-target coverage | 5 |
| **Raw total** | **13 executable checks** | **120** |
| **Normalized score** | `passedWeight / totalWeight * 100` | **100** |

Tailwind CSS 4 output is verified by the GUI build contract, not by this static scorecard: `npm run build` runs `npm run check:tailwind4`, which checks required generated utilities and rejects legacy `@tailwind`/`<alpha-value>` markers. The current GUI lockfile resolves `tailwindcss` and `@tailwindcss/vite` to 4.3.3.

The score is additive for iteration, but the release gate remains all-or-nothing: a passing score cannot override a failing build, test, security, governance, or strict Git-state gate.

## Closed-loop procedure

1. Capture a baseline from a clean or explicitly marked dirty commit. Record the viewport, theme, reduced-motion setting, active projection and evidence path.
2. Select one user journey. Examples: open navigation on a phone, switch Run Center, cancel a run, recover after an event gap, or submit a chat message.
3. Change only the owning surface and its adapter/test. Preserve RuntimeFacade and durable event contracts.
4. Add or update a regression test for the interaction and its failure/empty/unavailable state.
5. Run `python -B scripts/quality-native-gates.py --gate ui-ux-score`, then smoke-test 375, 768, 1024 and 1440 widths, including portrait/landscape where the surface changes.
6. Run the full GUI gate and compare score, test evidence, overflow result, focus order and console errors with the baseline.
7. Keep the change only when the score does not regress, no critical check fails, and the journey is better for keyboard, touch and reduced-motion users. Otherwise revert the cohesive batch, not an unrelated file.

## Review dimensions that are not safely static

Contrast parity, screen-reader announcement quality, focus-trap correctness in native dialogs, real Tauri event delivery, Provider latency, and hardware interaction require manual or integration evidence. The scorecard must mark these as separately verified or unverified; static source checks must never be presented as proof of them.
