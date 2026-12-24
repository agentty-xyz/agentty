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
  `docs/site/sass/_base.scss` from `design/base.css`, and `docs/site/static/mark.svg`,
  `docs/site/static/favicon.ico`, and the `theme-color` value in
  `docs/site/templates/partials/seo.html` from `design/`. Change the source and run
  `cargo run -p xtask -- design-tokens`.
- `docs/site/sass/site.scss` holds only site rules: layout sizes, tokens derived from
  other tokens, and where a shared component sits. Take type, spacing, widths, and
  control heights from the token scales, and change a rule another workspace shares in
  `design/base.css`. `design/DESIGN.md` says what placing a component allows; the
  `design-gallery` hook names a rule that restyles one.
- Use the shared components' classes in templates, and mark rendered Markdown containers
  with `prose`. Scripts and templates read colors and fonts from the custom properties
  at runtime.
- Load no font from another origin except the home page's display face. The theme switch
  leaves the `theme-color` meta at the default theme's value.

## Header

- The repository widget shows `extra.agentty_version` from `docs/site/config.toml`,
  which the `bump-version` skill sets; the `docs-site-tests` hook fails while it differs
  from the workspace version in the root `Cargo.toml`.
- The star count is the one thing the header asks GitHub for, from the browser after the
  page loads. It stays hidden until the request succeeds; never render a placeholder or
  a build-time number.
- The theme toggle holds one glyph per theme, and CSS shows the one for the `theme-dark`
  class that the head script sets before the first paint. Keep it hidden without
  JavaScript, and keep its `agentty-themechange` event for the scripts that repaint.

## Documentation Version

- The site publishes `main`, not a release.
  `docs/site/templates/partials/docs-version-notice.html` says so on every page under
  `/docs/`, names `extra.agentty_version` as the latest release, and links to the docs
  source at its tag. Every template that renders such a page includes it; the
  `docs-site-tests` hook builds the site and fails on a page without it.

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
