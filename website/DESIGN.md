---
version: "alpha"
name: "Monot"
description: "Cream ground, black bars and code, lime for what Monot remembers. Manrope in two weights, PT Mono for code, square corners, areas of colour in place of borders."
scheme: "light"
colors:
  ground: "#FBFEE9"
  ink: "#000000"
  lime: "#E6FF75"
  peri: "#829AFF"
  peach: "#FFC075"
typography:
  headline-display:
    fontFamily: "Manrope"
    fontSize: 66px
    fontWeight: 600
    lineHeight: 1.06
    letterSpacing: -0.04em
  headline-lg:
    fontFamily: "Manrope"
    fontSize: 45px
    fontWeight: 600
    lineHeight: 1.14
    letterSpacing: -0.035em
  body-md:
    fontFamily: "Manrope"
    fontSize: 16px
    fontWeight: 400
    lineHeight: 1.6
  code:
    fontFamily: "PT Mono"
    fontSize: 14px
    fontWeight: 400
  script-assamese:
    fontFamily: "Noto Sans Bengali"
rounded:
  none: 0px
spacing:
  unit: 4px
  section: 152px
  max-width: 1440px
---

# Monot

Monot is a plugin for Claude Code, Codex and OpenCode that tells your next coding session about the branch, the repo and you. This file describes the site in `website/`.

To preview the site, open `website/index.html` in a browser, or run `python3 -m http.server -d website` and open http://localhost:8000. There is no build step.

The layout follows https://unkey.dev, the colours https://brainsave.ai and the type https://stackblitz.com. Three changes make the layout our own: areas of colour replace its hairline boxes, the headline and the pictures are wider, and the first paragraph of the landing page sits in the right column above the buttons.

## Files

- `index.html` is the landing page. `docs/*.html` are the docs pages. `style.css` and `site.js` serve every page.
- The docs pages are the full reference, and you edit them by hand. Every page holds its own copy of the nav, the list of pages and the footer, so a change to one of them goes into all 13 files. Extra headings give each page its "On this page" list. The README is a short front page that links to them.
- `assets/` holds copies of `monot-symbol.svg` and `favicon.svg`. The symbol is always black on a lime square. Browsers keep a tab icon for days, so when `favicon.svg` changes, raise the number in `favicon.svg?v=2` on every page. `favicon.ico` is the same icon for browsers that do not read an SVG icon. The wordmark, horizontal and stacked files in `assets/logo/` draw the name OpenRecall, the project's earlier name, so the site sets "monot" as live text beside the symbol.
- `assets/agents/` holds the logos of the three coding agents, each the unchanged file of its owner: Claude Code from https://www.anthropic.com/press-kit, Codex from https://openai.com/brand/ and OpenCode from https://opencode.ai/brand. Never recolour, crop or redraw them. The Codex file has its clear space built in, and the OpenCode file keeps sharp edges only in steps of 39 by 7 pixels.
- Every page loads gtag.js (Google Analytics, measurement ID G-XY8P7ZVPV5) from www.googletagmanager.com.

## Colour

| Token | Value | Meaning |
| --- | --- | --- |
| ground | `#FBFEE9` | the page, and text on black |
| ink | `#000000` | text, black sections, the nav bar, code blocks, the current docs page in the list |
| lime | `#E6FF75` | what Monot remembers or adds, the Monot column of a comparison, the install cell and panel, copy buttons on the landing page |
| peri | `#829AFF` | your prompt, the selected prompt, hover, keys in code |
| peach | `#FFC075` | a caution, a cost or a miss |

Areas and quiet text are `color-mix()` of ground and ink. `.on-ink` and `.code` swap the two. Text contrast is at least 4.5:1 everywhere. Use peach only for its meaning, never as decoration. `monot dashboard` uses the same lime and peach, set in `src/dashboard/ui.rs`.

## Type and layout

- Manrope for everything, PT Mono for code, paths, branch names and file contents. Headings are 600. On the landing page, the second sentence of a section heading is 300, on its own line.
- Body text is 16px, labels 14 or 15px. Sentence case. No label above a heading.
- Ligatures are off, because Manrope joins `--` into one dash.
- Assamese script (`মনত`) uses `"Noto Sans Bengali", "Kohinoor Bangla", "Bangla Sangam MN", sans-serif`.
- The page is up to 1440px wide, with a margin of 16, 32 or 36px and breakpoints at 600, 905 and 1240px.
- Corners are square. Panels have a 4px gap and no border. A lime note has one cut corner.

## Landing page

Sequence: nav, hero, strip, `#agents` with the logos of the coding agents, `#how-it-works`, `#demo`, `#selective`, `#privacy`, `#evals`, `#dashboard`, `#compare`, `#faq`, `#install`, footer. The nav of the docs pages links to four of these, so keep the names. A text and picture split is 5 to 7.

- **Week.** The hero picture: three branches and two facts over five made-up days. Thin black lines are turns, and lime is what Monot carries from one session to the next. `main` has no record.
- **Demo.** Three scenarios, with or without Monot. CSS `:has()` shows the chosen state, and the hidden one keeps its space, so a switch moves nothing. The state without Monot stays fair: the assistant can search Git and read its own notes.
- **Memory explorer.** The results come from the real binary. `python3 eval/site_examples.py` writes them, and the exact text in the demo, between the `<!-- example:NAME -->` comments. `--check` says when they are out of date. Never edit them by hand, and never compute a score in the browser.
- **Benchmarks.** One mark for each case. `site.js` draws the marks from the "35 of 42" text beside them. A miss is short and hollow as well as peach, so colour is not the only sign. `pages.yml` fills every `data-eval` element from `eval/public/result.json` at deploy, and the committed HTML holds one published run for a local preview. The deploy runs no benchmark.
- **Film.** A native `<dialog>`. Escape, the close button and a click outside close it, and closing pauses the film. `#film` in the address opens it. Without JavaScript the link opens the file, and the transcript is on the page.
- **Tabs.** Arrow keys, Home and End move between tabs. `data-later` hides the other panels before the first paint. Every panel shows when JavaScript is off or `site.js` does not load.

## Docs pages

- **Columns.** The list of pages (224px), the article and the "On this page" list (208px). "On this page" needs 1240px. Under 905px the list of pages becomes a "Docs menu" disclosure above the article. Text is at most 72 characters wide, and tables and code use the full column.
- **Code block.** Black, with the language and a copy button above the code. Comments are quiet and TOML or JSON keys are periwinkle. `code-wrap` wraps long lines. `code-monot` makes the block a lime note, for text that Monot adds to a prompt and nothing else.
- **Table.** Rows are areas with a 4px gap. A table scrolls inside its own box on a phone. `table-fit` has equal columns, and its last column is Monot.
- **Details.** The same disclosure as the FAQ of the landing page.

## On every page

- **Nav.** One black bar with the links, then a GitHub cell and the lime install cell. Under 905px the links and GitHub move into "Menu".
- **Star count.** Off: `SHOW_STARS` in `.github/workflows/pages.yml` is `'false'`, so the deploy does not ask GitHub for it and the GitHub cell shows only its name. When it is `'true'`, the cell shows the repo's star count, such as `★ 1.2k`. `pages.yml` writes it into every page at deploy, so it is at most 24 hours old (the deploy also runs daily), and the browser makes no request for it. It shows no number when the count could not be read at deploy.
- **Tag line.** "Tells your next coding session about the branch, the repo and you." Under the headline "New session. Same train of thought.", use the short form "Remembers the branch, the repo and you." In the page descriptions, `llms.txt`, `Cargo.toml`, `package.json`, `.claude-plugin/marketplace.json` and `plugin/.claude-plugin/plugin.json`, "Memory for Claude Code, Codex and OpenCode, with one handoff record per feature branch." follows it, so change all of them together. `codex-plugin/` still has older text, because a change there makes every Codex user approve the hooks again. Change it with the next release that edits that folder anyway. A new feature goes under the branch, the repo or you, and the tag line stays the same.
- **Share image.** Each page has its own 1200 by 630 PNG in `assets/og/`, named in `og:image` and `twitter:image`. The landing page shows its headline on a lime record between two sessions. A docs page shows its title, one line of text and a picture made from the examples on that page. `../assets/og.html` holds all 14, one section for each, and the id of a section is the file name. After a change there, draw the image again with the command below, and raise the number in `?v=2` on that page, because apps keep a share image by its address. The share image of the GitHub repo is `home.png`, uploaded by hand in the settings of the repo.

  ```sh
  # from the root of the repo, for the image home.png
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" --headless --hide-scrollbars --window-size=1200,630 \
    --virtual-time-budget=5000 --screenshot=website/assets/og/home.png "file://$PWD/assets/og.html#home"
  ```
- **Copy button.** The label changes to "Copied" for 2 seconds, and a polite live region says it. If the browser refuses the clipboard, the text is selected.
- **Trademark line.** Every footer ends with "Claude and Claude Code are trademarks of Anthropic, Codex is a trademark of OpenAI, and OpenCode is a trademark of Anomaly. Monot is not affiliated with or endorsed by Anthropic, OpenAI or Anomaly."

## Motion

The lime records of the week grow once, on load. State changes take 150 to 200ms, and a pressed button scales to 0.97. With `prefers-reduced-motion: reduce` nothing moves. Nothing waits for a scroll. Every hover rule sits inside `@media (hover: hover) and (pointer: fine)`.

## Do's and don'ts

- Do keep every claim's condition next to it: "macOS on Apple silicon" by the install command, what goes online by "on your disk".
- Do use real-looking, clearly made-up data.
- Don't round corners, add shadows, or use gradients that read as gradients.
- Don't use mascots, photos or AI imagery.
- Don't hardcode a colour outside `:root`; derive tints with `color-mix()`.
