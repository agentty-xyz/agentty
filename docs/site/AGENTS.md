# Documentation Site

Applies to site configuration, templates, content, and static assets.

## Search

- Keep `build_search_index`, the `[search]` configuration, generated-index loading,
  sidebar behavior, and the `/docs/` result filter consistent when changing search.
- For search changes or broad documentation changes, verify rendered search by title and
  body terms in addition to the root docs-site checks.

## Styles

- Design values and the self-hosted monospace face live in `design/tokens.json`.
  `docs/site/sass/_tokens.scss` and `docs/site/sass/_fonts.scss` are generated from it,
  and `docs/site/sass/site.scss` loads them with `@use`; keep only site-specific layout
  sizes and tokens derived from other tokens in `site.scss`, and take type, spacing,
  widths, and control heights from the token scales. Load no font from another origin
  except the home page's display face.
- Shared foundations and components live in `design/base.css`, which
  `docs/site/sass/_base.scss` copies for `site.scss` to `@use` after the tokens and
  fonts. Change a rule there when another workspace shares it, and keep site-only rules
  in `site.scss`. Use the shared components' classes in templates, and mark rendered
  Markdown containers with `prose`. `site.scss` may place a shared component (margins,
  position, flex or grid placement, width) but not restyle it; the `design-gallery` hook
  compares the compiled stylesheet with `design/gallery.html` and names any rule that
  does.
- `docs/site/static/mark.svg`, `docs/site/static/favicon.ico`, and the `theme-color`
  value in `docs/site/templates/partials/seo.html` are generated from `design/`; change
  them there. Scripts and templates read colors and fonts from the custom properties at
  runtime. The theme switch leaves the `theme-color` meta at the default theme's value.

## Header

- The repository widget shows `extra.agentty_version` from `docs/site/config.toml` as
  the version. The `bump-version` skill sets the value, and the `docs-site-tests` hook,
  which runs `docs/site/tests`, fails while it differs from the workspace version in the
  root `Cargo.toml`.
- The star count is the one thing the header asks GitHub for, from the browser after the
  page loads. It stays hidden until the request succeeds; never render a placeholder or
  a build-time number.
- The theme toggle holds one glyph per theme, and CSS shows the one for the `theme-dark`
  class that the head script sets before the first paint. Keep it hidden without
  JavaScript, and keep its `agentty-themechange` event for the scripts that repaint.

## Search Engine Metadata

- `docs/site/templates/partials/seo.html` owns titles, descriptions, canonical URLs,
  social tags, and structured data; templates must not emit their own.
- List each canonical URL once in the generated sitemap; keep redirecting sections out.
- Give every page and section a specific `description`.

## Feature Pages and Assets

- Each E2E test's `FeatureTest::zola()` metadata owns its generated feature title,
  description, and weight.
- Keep feature GIFs and same-named PNG posters paired under
  `docs/site/static/features/`; use `skills/refresh-feature-recordings/SKILL.md` for
  generation and verification.
