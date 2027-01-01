+++
title = "Managing Docs with Zola"
description = "Recommended structure and front-matter conventions for maintaining docs in Zola."
weight = 8
aliases = [ "/docs/contributing/managing-docs-with-zola/"]
+++

<a id="managing-docs-introduction"></a> Use these conventions to keep Agentty
documentation maintainable as it grows.

<!-- more -->

## Keep URLs Stable

- Keep documentation under the `content/docs/` section, whose directory name keeps the
  canonical route at `/docs/`.
- Published READMEs keep their links for good, so an old URL must keep leading
  somewhere. When moving or renaming a page, add its old URL to `aliases` in the page's
  front matter.
- When removing a page, move its URL and its aliases to `aliases` of the page that now
  holds its content, or of the home page, `content/_index.md`.
- `tests/old-urls.json` lists the old URLs and where each leads, and the
  `docs-site-tests` hook builds the site and follows every one. Add each URL you move or
  remove.
- For paragraph-level deep links, add an explicit HTML anchor before the paragraph, such
  as `<a id="some-paragraph-id"></a>`. The page renders a `#` affordance next to it so
  readers can copy the link.

## Describe the `main` Branch

- Every push to `main` that touches the site publishes it, so a page can describe an
  option before a release has it. Describe what `main` does.
- `templates/partials/docs-version-notice.html` puts a notice on every documentation
  page that says so, names the latest release from `extra.agentty_version`, and links to
  the docs source at that release's tag. Include it in any new template that renders a
  page under `content/docs/`.

## Use Section Metadata Deliberately

- Set `sort_by = "weight"` and define page `weight` values for intentional ordering.
- Keep `page_template` on the docs section so all guides share a consistent layout.
- When a section's `_index.md` is a page to read, such as a tool's overview, set
  `template = "docs-page.html"` in its front matter and `overview = true` under
  `[extra]`. The first gives it the layout of the other pages, and the second adds it to
  the navigation as `Overview`.
- The overview at `/docs/` gives each section a row with its title, its `description`,
  and links to its first three pages by `weight`, or to its first three headings when it
  has no other page. Set `shared = true` under `[extra]` in the `_index.md` of a section
  that is no tool, and its row moves to the group of what every tool shares.
- Keep `build_search_index = true`, use the `fuse_json` format in the `[search]`
  configuration, and keep every documentation page in the index.
- The search in the page header covers documentation and blog posts. The documentation
  sidebar uses the same generated index and filters its results to `/docs/` routes.

## Keep Search Metadata Complete

- `templates/partials/seo.html` derives the title, meta description, canonical URL, Open
  Graph and Twitter tags, and JSON-LD for every page. Do not add per-template `<title>`
  or canonical tags.
- Give every page and section a specific `description` of about 150 characters; it
  becomes the search snippet and social preview text.
- Set `extra.seo_title` only when the generated `<page> | Agentty <Section>` title does
  not fit, and keep it under 60 characters.
- `static/social-card.png` is the 1200x630 link preview for every page. It shows the
  home page glyph art and hero text. Regenerate it from the repository root with
  `bun docs/site/scripts/social-card.mjs` when the hero text, `static/glyph-art.js`
  scenes, or the theme colors change. The script needs network access for `bun x` and
  the glyph font.

## Preserve the Site Design System

- Treat `design/tokens.json` at the repository root as the source of truth for color,
  typography and its type scale, spacing, column width, control height, radius, shadow,
  and motion tokens and for the self-hosted monospace face.
  `cargo run -p xtask -- design-tokens` generates `sass/_tokens.scss`,
  `sass/_fonts.scss`, and the `theme-color` value in `templates/partials/seo.html` from
  it; never edit those by hand. Keep only site-specific layout sizes, such as the
  sidebar width, in `sass/site.scss`. Extend an existing token before adding a raw
  visual value: the `check-design-tokens` hook rejects raw colors in stylesheets and in
  the scripts and templates under `templates/` and `static/`, and any color pair below
  its contrast minimum. Scripts read token values at runtime with `getComputedStyle`.
- The brand mark and favicon live in `design/`. The same command copies them to
  `static/mark.svg`, which `templates/base.html` inlines, and `static/favicon.ico`.
- Follow `design/DESIGN.md` for color roles, typography, both themes, accessibility, and
  components. The shared foundations and components it describes live in
  `design/base.css`, which reaches the site as the generated `sass/_base.scss`, and
  `design/gallery.html` shows each of them in every state. Use their class names in
  templates, and render Markdown through the `render_prose` component, which marks it
  with `prose` and lets a wide table scroll inside itself; `sass/site.scss` may place a
  shared component, its margins, position, and width, but not restyle it. The
  `design-gallery` hook builds the site and fails when the compiled stylesheet renders a
  component differently from the gallery; it needs a Chromium-based browser, found
  through `CHROME_PATH` or the usual install paths.
- Write the widths where the header changes its layout in `em`, so that it also wraps
  when a reader enlarges the browser's text. The `docs-site-tests` hook checks this.

## Scale with Nested Sections

- Group larger topics into nested sections (`content/docs/<topic>/_index.md`).
- Render navigation from `get_section(...).subsections` so new sections appear
  automatically.
- Use `transparent = true` only when subsection pages should be merged into the parent
  listing.

## Prefer Mermaid for Diagrams

- Use fenced `mermaid` code blocks for flow, lifecycle, and architecture diagrams
  instead of ASCII trees.
- Keep node labels concise. The docs-page template handles theme-aware rendering and
  adds `fit`, zoom, and drag-to-pan controls, so no wrapper markup is needed.

## Bind Numbers to Constants

On a page that sets `api_reference = true` under `[extra]` in its `+++` front matter, a
number can follow a Rust constant: write the comment `<!--=Name-->` right after its
digits, with no space, as in `10<!--=ACCEPTANCE_CRITERIA_MAX--> criteria`.

- `Name` is `CONSTANT` at the top level of one of the files that `api_constants` under
  `[extra]` lists, `Type::CONSTANT` in an inherent `impl` block in the listed file that
  defines `Type`, or `Type::default().field` in the struct literal that `impl Default`
  returns there.
- A definition may use integer literals, `+`, `-`, `*`, `<<`, parentheses, and other
  constants named as the compiler resolves them: a bare name only as a top-level
  constant of the same file, `Self::NAME`, or `Type::NAME` of a type one listed file
  defines. A constant imported with `use`, a `crate::` path, a generic parameter, a
  local item, and anything else fails instead of reading a constant of the same name.
- `:KiB`, `:MiB`, or `:GiB` after the name divides the value, which must be a whole
  number of that unit, and the unit must follow the comment:
  `64<!--=MAX_BODY_BYTES:KiB--> KiB`. These three are the only units.
- A number written with thousands separators, such as `65,536`, keeps them when it is
  rewritten. `mdformat` never wraps the digits apart from the comment, and a line break
  between the comment and the unit is allowed in a paragraph, a list, and a block quote.
- `cargo run -q --locked -p xtask -- api-docs` rewrites a number that no longer equals
  its constant. The `check-api-docs` hook fails on such a number, on a constant it
  cannot find or read, on a marker it cannot bind, and on a marker on a page without the
  front matter flag, and names the reason. `<!--=-->` marks a number as deliberately not
  bound.

What a bound number does not guarantee:

- The words beside the number are not checked: only the unit a marker names is, and
  never against what the constant means. "At most", ranges, and plurals are the
  sentence's.
- Only top-level constants of the listed files are read: not a constant in an inline
  module, a `static`, or a trait constant, which fail as unreadable.
- `cfg` is not evaluated: a constant only tests compile is refused, and two constants of
  one name under other conditions fail as defined more than once.
- A number in a code span, a code fence, or raw HTML is not bound; a `Duration`, a
  decimal unit, or milliseconds shown as seconds cannot be bound.

## Authoring Workflow

1. Create a Markdown page under `content/docs/` with `title`, `description`, and
   `weight` front matter.
1. Add a `<!-- more -->` break so docs listings show concise summaries.
1. Use Zola `@/...` links for internal Markdown pages so renamed or missing targets fail
   validation instead of producing deployed `.md` links.
1. Keep every pipe-table header, delimiter, and body row on its own source line. Prefer
   short titled blocks when cells need full sentences.
1. Zola renders page content as a Tera template, so two opening braces, such as a GitHub
   Actions expression in a code block, break the build: put Tera's `raw` and `endraw`
   tags, each on its own line, around the block that holds them.
1. Run `prek run zola-check --all-files --hook-stage manual` before publishing, then
   test sidebar search with a title and a term that appears only in page content.
