---
version: "alpha"
name: "Monot"
description: "Lowercase mono on dark graphite graph paper: hairline figure frames, dotted grids, square buttons, a light orange as ink and one apricot call to action."
scheme: "dark"
colors:
  primary: "#fb923c"
  on-primary: "#1f1e1c"
  brand: "#c2410c"
  surface: "#1f1e1c"
  surface-container: "#2a2927"
  on-surface: "#f8f7f4"
  on-surface-variant: "#bfbdbb"
  fg-dim: "#878683"
  cta: "#fdba74"
  cta-hover: "#fb923c"
  key: "#fff7ed"
  night: "#1f1e1c"
  ok: "#86b386"
typography:
  headline-display:
    fontFamily: "Azeret Mono"
    fontSize: 56px
    fontWeight: 500
    lineHeight: 1.05
    letterSpacing: -2px
  headline-lg:
    fontFamily: "Azeret Mono"
    fontSize: 34px
    fontWeight: 500
    lineHeight: 1.25
    letterSpacing: -1.5px
  body-md:
    fontFamily: "Azeret Mono"
    fontSize: 13px
    fontWeight: 500
    lineHeight: 1.65
  body-docs:
    fontFamily: "Azeret Mono"
    fontSize: 14px
    fontWeight: 400
    lineHeight: 1.75
  label-md:
    fontFamily: "Azeret Mono"
    fontSize: 12px
    fontWeight: 600
rounded:
  none: 0px
spacing:
  unit: 4px
  section: 72px
  max-width: 1180px
---

# Monot

> An engineering notebook for a memory plugin: lowercase monospace on dark graphite graph paper, every product visual drawn as a numbered figure in a hairline frame, a light orange as the one ink colour, and one apricot install button.

Monot is a Claude Code plugin that gives a new session the state of the last session on the same branch, plus a few matching memories.

Terms used below: the *hero* is the first screen of the landing page; the *install band* is the full-width orange section near the end; the *column rules* are the six faint vertical lines at sixths of the 1180px column (a *k/6 rule* is the line k sixths of the way across from the column's left edge: the *middle rule* is the 3/6 rule, and the *4/6 rule* is one sixth to its right); the *feature rail* is the tab list in "how it works"; a *numbered figure* is a framed product picture labelled `fig. N`; the *primary button* is the light "read the docs" button and the *install button* is the apricot "install" button in the nav.

This is the design of the site in `website/`. It uses the "Wrap" flavor (https://flavors.design/f/wrap). The colours come from the Monot logo in the repo's `assets/logo/` folder: orange `#C2410C` and warm ink `#1C1917`. The motion rules follow Emil Kowalski's design engineering skills (github.com/emilkowalski/skills).

To preview the site, open `website/index.html` in a browser, or run `python3 -m http.server -d website` and open http://localhost:8000. There is no build step.

## Files

- `index.html` is the landing page. `docs/*.html` are the docs pages. `style.css` and `site.js` serve every page.
- The docs pages are the full reference, and you edit them by hand. Extra headings give each page its "on this page" list. The README is a short front page that links to them.
- `assets/` holds copies of `monot-symbol.svg` and `favicon.svg`. The wordmark, horizontal and stacked files in `assets/logo/` draw the name OpenRecall, the project's earlier name, so the site sets "monot" as live text beside the symbol.

## Colors

The site is dark: `color-scheme: dark` and `<meta name="theme-color" content="#1f1e1c">` on every page. The table uses the CSS variable names from `style.css`; the front matter uses the DESIGN.md role names for the same values: primary is accent, on-primary is ink, brand is brand, surface is bg, surface-container is bg-2, on-surface is fg, on-surface-variant is fg-muted, fg-dim, cta, cta-hover, key, night and ok keep their names. `night` (graphite-900) is used only to darken the hover of the install tabs on the orange band. The neutrals come from the Graphite scale, `--graphite-50` to `--graphite-900` in `:root` (#f8f7f4, #ecebe8, #d9d7d4, #bfbdbb, #a3a19f, #878683, #6d6c69, #535250, #3b3a38, #1f1e1c). The burnt orange `#c2410c` of the Monot logo fails WCAG AA (4.5:1 for text, 3:1 for large text) as text on graphite-900 (about 3.2:1), so it fills only the install band and the logo; orange text uses the lighter `#fb923c`.

| Role | Value | Use |
| --- | --- | --- |
| bg | `#1f1e1c` (graphite-900) | the page, under the dot grid; the footer |
| bg-2 | `#2a2927` (60% graphite-900, 40% graphite-800) | the nav, figure panels, code blocks, inline code, the selected tab |
| fg | `#f8f7f4` (graphite-50) | headlines, body text, the primary button fill |
| fg-muted | `#bfbdbb` (graphite-300) | ledes, notes, figure bars, code comments, unselected tabs |
| fg-dim | `#878683` (graphite-500) | decoration only, never text |
| ink | `#1f1e1c` (graphite-900) | text on light fills: the primary button, the install button, selections |
| accent | `#fb923c` | eyebrows, numbers, links, figure keys, code keys, the typing caret, focus rings |
| brand | `#c2410c` | the install band fill and the logo; never text on the dark page |
| accent-fg | `#ffffff` | text on the band |
| cta | `#fdba74` | the install button; the band button hovers to it |
| cta-hover | `#fb923c` | install button hover |
| key | `#fff7ed` | the eyebrow on the band |
| ok | `#86b386` | strings in code, the "copied" label |
| border | `color-mix(in srgb, var(--graphite-50) 16%, transparent)` | every frame and rule |
| line | `color-mix(in srgb, var(--graphite-50) 7%, transparent)` | dot grids, column rules, row lines, the selected rail tab |

Contrast: fg on bg is about 15.6:1 and on bg-2 about 13.5:1; fg-muted 8.9:1 and 7.7:1; accent 7.4:1 and 6.4:1; ok 7.0:1 and 6.1:1; ink on cta about 9.9:1 and on accent 7.4:1; white on the band 5.2:1. Text on the band is pure white, because a translucent white falls below AA there.

## Typography

- One family: `"Azeret Mono", ui-monospace, SFMono-Regular, Menlo, monospace`, loaded from Google Fonts at 400, 500 and 600. So every page view sends a request to fonts.googleapis.com.
- Every page loads gtag.js (Google Analytics, measurement ID G-XY8P7ZVPV5) from www.googletagmanager.com.
- Display 56px / 1.05 / -2px (40px under 900px, 32px under 760px; in the two-column hero at 1100px and wider, clamp(40px, 3.6vw, 44px) / -1.5px, so it stays three lines). Section headlines 34px / 1.25 / -1.5px. Both are weight 500 and sentence case. Headlines end with a full stop.
- Landing body 13px / 1.65 at 500 in fg-muted; ledes 14px. Docs body 14px / 1.75 at 400 in fg, at most 46rem wide.
- Labels, buttons, nav and eyebrows are lowercase at 12px. Eyebrows read `# section name` in orange. Nothing is set under 12px.

## Layout

- Max width 1180px with 24px gutters (16px under 760px).
- The landing page sits on graph paper: a 22px dot grid and fixed column rules at sixths of the max width. Docs pages are plain graphite-900, with no grid, for reading.
- Landing order: hero (eyebrow, headline, one subhead and the highlighted no-API-key line on the left; install choices and a one-line note on the right at 1100px and wider, one column below 1100px; then figure 1 at full width with a one-sentence caption above it and the longer explanation and "read the docs" below it), "without monot" (figure 2), "how it works" (feature rail with figures 3 to 6), "what monot leaves out" (five numbered rules), "memory layers" (figure 7), "where your data goes" (six stat cells), the orange install band, footer. The first fold holds about 60 words outside the code block.
- At 1100px and wider every section splits at the middle column rule: eyebrow and h2 on the left half, the lede on the right half (24px inside the rule, its cap height level with the h2's). Boxes (figures, the feature rail, the stat cells, the hero's install box) reach the outer column rules, and their inner dividers sit on rules: the rail and figure 2 split at the middle rule, the stat cells at the thirds.
- Docs grid: 220px sidebar, the article, a 200px "on this page" list. The "on this page" list drops under 1100px. Under 760px the sidebar becomes a "docs menu" disclosure at the top of the article.

## Components

- **Numbered figure.** A hairline frame, a bg bar `>_ ── [ fig. N · name ] ── ⌗`, then a bg-2 body with its own 26px dot grid. Every product visual is a figure. Under 760px the bar drops its rules and the title truncates.
- **Install choices.** Two tabs, "in your terminal" and "paste into claude code", over a docs code block each: the three install commands (they scroll sideways, never wrap) and the Claude Code install prompt (it wraps). Each block has its own copy button. Arrow keys, Home and End move between tabs; the terminal tab is selected first. Without JavaScript both blocks show. The hero and the band use the same component.
- **Memory layers figure (figure 7).** It shows Monot's folders as a tree and the routes by which each part reaches one session. A file tree drawn as a nested list with hairline (border) connectors, 12.5px node names in fg at 600 and 12px notes in fg-muted; a route note under a node is orange with a leading arrow. The one highlighted node takes the handoff record's orange left edge from figure 1; a node that does not exist is struck through in fg-dim. The session panel is the right third on bg, with a hairline divider on the 4/6 rule at 1100px and wider and below the tree under 1100px. Its edges are orange 1px lines with a CSS triangle head: into the session for the incoming routes, out of it for extraction. No motion.
- **Star count.** The nav's github link shows the repo's star count, such as `★ 1.2k`, fetched by site.js from api.github.com and cached in localStorage for 1 hour. Its space is reserved, so the nav does not shift; it shows no number when the request fails. On phones the github link and its count are hidden with the other nav links.
- **Sponsor link.** Plain text, "sponsor ♥", to the author's GitHub Sponsors page: just before the github link in the nav above 900px (the star count's reserved space then ends the row, so the gaps stay even), and last in every footer's links at all widths. No badge image.
- **Claude Code mark.** Anthropic's official Claude Code logo, the Slate version from Anthropic's press kit (`assets/claude-code-logo.svg`, the file exactly as published: never redrawn, recoloured, cropped or combined with the Monot mark). It sits on a light badge that we draw in CSS (graphite-50, 4px radius, the one rounded shape on the site, because the logo is made for light grounds): after "for" in the nav at 11px tall (9px under 760px) and after "# memory plugin for" in the hero eyebrow at 12px tall, always smaller than the 26px Monot symbol.
- **Trademark line.** Every page footer ends with "Claude and Claude Code are trademarks of Anthropic. Monot is not affiliated with or endorsed by Anthropic." in fg-muted at 12px.
- **Copy button.** Square, hairline. On click the label crossfades from "copy" to "copied" for 1.6 s, and a polite live region says "copied".
- **Feature rail.** A tab list on the left (orange number, 17px title, 12.5px text), one figure on the right. Arrow keys, Home and End move between tabs. Without JavaScript every panel shows.
- **No-API-key line.** One line under the hero subhead in a hairline box on bg-2, 14px fg text with its first clause in accent at 600. The only highlighted line in the hero.
- **Rules list.** Five numbered rows in one hairline box that reaches the outer column rules: a two-digit accent number and a 15px title on the left half, the 12.5px fg-muted rule on the right half from the middle rule (one column under 1100px).
- **Stat cells.** Six hairline cells, three to a row (two under 900px, one under 760px): a 22px orange figure, then one plain sentence.
- **Band.** Full-bleed brand orange (`#c2410c`) with a white dot grid, a dark (bg) button with accent text that hovers to apricot, and the install choices.
- **Buttons.** Three kinds, all square: the install button (apricot `cta` fill, ink text) in the nav hovers to `cta-hover`; the primary button (fg fill, ink text, "read the docs") hovers to an accent fill with ink text; the band button (bg fill, accent text, "read the install guide") sits on the install band and hovers to apricot with ink text.
- **Docs code block.** A bar with `[ lang ]` and a copy button, then the code. Shell comments are fg-muted, TOML and JSON keys orange, strings in ok (`#86b386`).

## Motion

Values come from Emil Kowalski's skills: `--ease-out: cubic-bezier(0.23, 1, 0.32, 1)`, colour changes 150ms `ease`, press feedback `scale(0.97)` over 160ms.

- **Figure 1, the hero figure "what claude sees", plays once per visit**, when its prompt line is fully on screen. It explains the product, so it is allowed to run longer than UI motion. The prompt types in (22 to 48ms a character, after 500ms), the caret shows only while typing, then the separator fades (300ms), the handoff record reveals top to bottom with `clip-path` (700ms, 80ms later), and the recalled memory fades and rises 6px (400ms, 560ms later). Space for every part is reserved from the first frame, so nothing below moves.
- The finished figure is the default HTML. The inline script hides the parts and plays them; without JavaScript, or with `prefers-reduced-motion: reduce`, the figure shows its final state at once.
- Buttons and copy buttons scale to 0.97 on `:active`; reduced motion drops the scale.
- The copy label crossfades with a 2px blur and `scale(0.9)` over 200ms.
- Every hover rule sits inside `@media (hover: hover) and (pointer: fine)`. Hovers recolour; nothing lifts or moves.
- Apart from figure 1, press feedback, the copy label and hover colours, nothing animates: no section entrances, no scroll reveals, no motion on tab changes.

## Do's and don'ts

- Do draw product visuals as numbered figures with real-looking, clearly made-up data.
- Do keep every claim's condition next to it: "macOS on Apple silicon" by the install command, "with a Claude plan login" by "costs nothing extra".
- Do use orange as ink, and fill with it only in the install band.
- Don't round corners, add shadows, or use gradients that read as gradients.
- Don't use mascots, photos or AI imagery.
- Don't hardcode a colour outside `:root`; derive tints with `color-mix()`.
