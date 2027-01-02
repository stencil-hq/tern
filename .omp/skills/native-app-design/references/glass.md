# Liquid Glass — rules, tokens, and codebase map

Every floating surface in Stencil's native apps uses the built-in `glass()` backdrop-filter function (`FilterFn::Glass` in `lib/css/src/values.rs`, converted in `lib/ui/src/paint/convert.rs`, rendered by `lib/gfx/src/glass.rs` and `lib/gfx/src/shaders/glass.wgsl`). Never hand-roll blur/saturate/rim stacks.

## 1. What `glass()` draws for you

- **Face:** wide blur plus a share of sharp detail (one-sided so dark detail fades under light glass and light detail under dark), chroma raised, blended toward the tint. No translucent `background` paint is needed.
- **Lens:** inward refraction over a band `0.6 × border-radius` along curved edges (square corners produce no lens).
- **Edge light:** a soft bead about a px inside the edge, strongest along the top, half along the bottom, a third as strong on dark glass (white on a dark face next to the dark hairline reads as a drawn stroke). Never add `-stencil-rim`, `inset 0 1px 0 …` highlights, or `--glass-hi` to glass.
- **Appearance:** follows the element's `color-scheme`. Small glass with `-stencil-backdrop-sense: auto` flips `color-scheme` under `:-stencil-backdrop-dark` / `:-stencil-backdrop-light`.
- **Size-dependent frost:** as the short side grows from `64px` to `160px`, the frost doubles automatically — pills and bars stay clear while menus, sheets, and palettes frost without a separate recipe. Past frosted (frost × 2 > 1 on large glass) the face keeps deepening toward its tint, passing an eighth of frosted's backdrop at frost 1, so frost above regular still acts on sheets and palettes.
- **Syntax:** `backdrop-filter: glass([clear | regular | frosted | <0..1>] [<formed%>] [, <tint>])`. `formed%` animates formation/dissolution (`none` interpolates from `0%`). `glass()` does nothing as `filter:`.

## 2. Where glass goes — and where it never goes

Glass belongs **only to the floating functional and navigation layer** above content:

| Layer / Surface | Use glass? | Material |
|---|---|---|
| Menus, context menus, popovers, completions, tooltips, toasts | Yes | `--pop-fill` + `--pop-filter` |
| Command palette, pickers, dialogs, alerts, prefs sheet | Yes | `--modal-fill` + `--modal-filter` over `--modal-dim` |
| Floating toolbars, tab pills, find bars, phone foot bars, PiP chips | Yes | `--pop-fill` + `--pop-filter` + `-stencil-backdrop-sense: auto` |
| Partial-detent sheets (e.g. phone medium detent) | Yes | `--modal-filter`, ramping to solid as it rises to full height |
| Media HUDs (lightbox, image/video/camera overlays, Carly live orb) | Yes | `glass(clear)` with bold bright glyphs (pair with a dim over bright media) |
| Small text-heavy floating cards (notification cards, inbox cards) | Yes | `glass(frosted, var(--glass-tint))` |
| **Content layer** (lists, tables, document bodies, cards/tiles in a scroll or canvas, inline chips, transcript items) | **Never** | Solid (`--bg-3`, `--bg-4`, `--bg-5`, `--fill-2`) |
| **Full-height reading sheets** (phone large detent, settled expanded pane) | **Never** | Solid (`--bg-6` / `--bg-3`) |
| **Glass on glass** (sticky headers/footers pinned inside a glass sheet) | **Never** | Plain `blur()` scroll-edge band (`--ov-frost`) or `mask-image` fade |
| **Non-interactive status badges** painted over content | **Never** | Solid chip or quiet fill (glass reads as interactive) |
| **Solid layout skins** (Tern dock layout) | **Never** | Solid `--dock-ink` (`--pop-filter: none`, `--modal-filter: none`) |
| **The open chat composer** (and a plugin's welcome card holding it), by the user's call | **Never** | Painted `--composer-face` over `--composer-filter`, rimmed (`omp-composer.css`); only the folded composer is small glass |

## 3. Picking a token or variant

Tokens are defined in `lib/theme-geist/styles/theme.css`, themed in `app/tern/styles/themes.css`, and contracted in `lib/kit/src/tokens.rs`:

- **Default floating chrome (`--pop-fill` / `--pop-filter`):** transparent fill + `glass()` (Tern: `glass(regular, var(--glass-tint))`). Use for menus, popovers, tooltips, toasts, bars, pills, find bars, and HUDs. Pair with `--pop-shadow` and `-stencil-backdrop-sense: auto` (switching to `--pop-shadow-busy` on `:-stencil-backdrop-busy`).
- **Modals and sheets (`--modal-fill` / `--modal-filter`):** same material for palettes, pickers, dialogs, prefs sheets, and phone sheets, paired with `--modal-shadow` / `--modal-shadow-busy` over `--modal-dim`.
- **`glass(clear)`:** only when **all three** hold: (1) over media-rich content (photos, video, camera, live glow), (2) the backdrop tolerates a dim if bright, and (3) foreground glyphs are bold and bright. Also used transiently on held slider/switch/segmented thumbs.
- **`glass(frosted)`:** for small surfaces carrying dense text where size alone (`<160px`) would not frost them enough (notification/banner/inbox cards), and for inactive-window recession.
- **Tints:** glass has no brand color by default — Tern's `--glass-tint` is the neutral theme hue, never the accent. The one exception is a single primary action on glass: `glass(regular, var(--accent-ring))`.
- **Glass inks:** `--glass-t1`..`--glass-t4` and `--glass-l1`/`--glass-l2` for ink and hairlines on small flipping glass.
- **When solid beats glass:** any reading surface, content card, list row, full-height sheet, or layout skin that deliberately opts out (dock).

## 4. Dynamic behaviors

Glass is a state, not a static skin:

1. **Glass → solid as a surface rises or settles for reading.** Phone sheets start as modal glass at the partial detent and ramp to opaque `--bg-6` via `--ps-rise` as they rise to full height. Omp phone sheets and pickers are glass at the medium detent and solid at large. The workplane expand droplet grows as `glass(clear)` → modal glass → solid card once settled. A lifted glimpse turns glass while dragged so panes underneath show through, then settles back to solid on drop.
2. **Held controls lift into `glass(clear)`.** Switches, sliders, and segmented thumbs stay solid at rest in the content layer and lift into `glass(clear)` only while pressed/dragged, returning to solid on release.
3. **The command palette stays frosted.** `#pal` sets `--modal-filter: glass(frosted, …)` at any Glass frost: its small quiet text falls under 4.5:1 on clearer glass over busy or opposite-toned panes.
4. **Unfocused window frosts.** On `html.inactive`, Tern switches `--pop-filter` and `--modal-filter` to `glass(frosted, var(--glass-tint))` so floating chrome visually recedes.
5. **Increase Contrast goes solid.** Under `@media (prefers-contrast: more)`, floats take opaque `--bg-6` / `--bg-6`, `backdrop-filter: none`, and a contrasting `1px` border/outline (the kernel also forces frosted if a raw `glass()` remains, as on the palette's card in the Dock layout).
6. **Small glass flips with its backdrop; large glass never flips.** Small pills, bars, and tooltips set `-stencil-backdrop-sense: auto` so `:-stencil-backdrop-dark` flips `color-scheme` and `--glass-t1..4` ink. Menus, sidebars, palettes, and sheets keep the app's `color-scheme`.
7. **Form with `formed%`, don't fade opacity.** Entrance keyframes ramp `backdrop-filter` from `glass(regular 0%)` (or `none`) to `var(--pop-filter)` / `var(--modal-filter)` while content fades on its own clock; exits unform the glass as the surface leaves.
8. **Scroll-edge bands inside glass sheets stay plain blur.** Sticky headers or footers pinned inside a glass sheet use plain `blur()` (`--ov-frost`) or a `mask-image` fade — never a nested `glass()`.

## 5. Do / Don't CSS

### Do

```css
/* Standard floating menu, popover, or bar */
.my-pop {
  background: var(--pop-fill);
  backdrop-filter: var(--pop-filter);
  box-shadow: var(--pop-shadow);
  -stencil-backdrop-sense: auto;
  &:-stencil-backdrop-busy { box-shadow: var(--pop-shadow-busy); }
}

/* Modal card (palette, picker, dialog) */
.my-modal {
  background: var(--modal-fill);
  backdrop-filter: var(--modal-filter);
  box-shadow: var(--modal-shadow);
  -stencil-backdrop-sense: auto;
  &:-stencil-backdrop-busy { box-shadow: var(--modal-shadow-busy); }
}

/* Small flipping glass pill */
.my-pill {
  background: var(--pop-fill);
  backdrop-filter: var(--pop-filter);
  box-shadow: var(--pop-shadow);
  color: var(--glass-t1);
  -stencil-backdrop-sense: auto;
}

/* Materialize via formed% */
@keyframes myGlassIn {
  from { backdrop-filter: glass(regular 0%); }
  to   { backdrop-filter: var(--pop-filter); }
}
```

### Don't (banned patterns)

```css
/* BANNED: hand-rolled blur/saturate stacks, -webkit-backdrop-filter, fake rims/faces */
.bad-glass {
  background: rgb(from var(--bg-6) r g b / 92%); /* BANNED: opaque face kills glass() */
  -webkit-backdrop-filter: blur(24px);               /* BANNED: no -webkit- prefix in native CSS */
  backdrop-filter: blur(24px) saturate(180%);        /* BANNED: use var(--pop-filter) / glass() */
  -stencil-rim: var(--rim);                          /* BANNED on glass: kernel draws its own light */
  box-shadow: inset 0 1px 0 rgb(255 255 255 / 40%);  /* BANNED on glass: no inset highlight */
}
```

Also banned: removed legacy tokens (popover/modal background or veil/tone tokens), `color-matrix()` glass workarounds, SVG `url(#…)` lens filters, and nesting `glass()` inside another `glass()` surface.

## 6. Codebase pattern map

Copy from these shipping implementations instead of inventing a new recipe:

| Behavior | Where to look |
|---|---|
| `glass()` CSS parser, UI conversion, GPU kernel | `lib/css/src/values.rs` (`FilterFn::Glass`), `lib/ui/src/paint/convert.rs` (`glass`), `lib/gfx/src/glass.rs`, `lib/gfx/src/shaders/glass.wgsl` |
| Base tokens (`--pop-*`, `--modal-*`, `--glass-t1..4`) | `lib/theme-geist/styles/theme.css`, `lib/kit/src/tokens.rs` |
| Theme tint (`--glass-tint`), `html.inactive` frost, `prefers-contrast: more` | `app/tern/styles/themes.css` |
| Materialize / leave keyframes (`glassIn`, `leaveOut`, `tnGlassIn`) | `lib/theme-geist/styles/motion.css`, `app/tern/styles/overlays.css` |
| Phone sheet detent ramp (glass → solid via `--ps-rise`) | `app/tern/src/view/phone_sheet.rs`, `app/tern/styles/phone-sheet.css` |
| Omp phone sheets & pickers (glass at medium detent, solid at large) | `app/tern-surface/styles/omp-phone.css`, `app/tern-surface/styles/omp-phone-pickers.css` |
| Held controls lifting into `glass(clear)` (switches, sliders, segmented) | `lib/kit/styles/base.css`, `lib/kit/styles/controls.css`, `app/tern-surface/styles/switch.css`, `app/tern-surface/styles/slider.css` |
| Workplane expand droplet (`glass(clear)` → modal glass → solid) | `app/tern/styles/workplane-xp.css` |
| Lifted glimpse (solid at rest, `--modal-filter` while dragged) | `app/tern/styles/glimpse.css` |
| Media HUDs & live orb (`glass(clear)`) | `app/tern/styles/file-phone-media.css`, `app/tern/styles/carly.css` |
| Frosted notification & inbox cards (`glass(frosted, var(--glass-tint))`) | `app/tern/styles/needs.css`, `app/tern/styles/banners.css`, `app/tern/styles/inbox.css` |
| Toasts (`--pop-filter`) | `lib/theme-geist/styles/palette.css` |
| Solid dock override (`--dock-ink`, `--modal-filter: none`) | `app/tern/styles/dock.css` |
| Scroll-edge plain `blur()` inside a glass sheet (no glass on glass) | `lib/kit/styles/prefs.css`, `app/tern-surface/styles/omp-prefs.css` (`--ov-frost`) |
