+++
title = "Website analytics"
description = "How Agentty measures use of this website."
template = "website-analytics.html"
+++

This website uses PostHog to measure visits. Until you make a choice, PostHog records
the pages you view, how long each page stays open and how far you scroll it, and which
GitHub, installation, and Agentty Platform controls you use, but keeps its identifier
only in page memory, so visits are not connected. Installation events contain only the
method you selected or copied (`npm`, `Bun`, `pnpm`, `npx`, `cargo`, or `sh`). If you
allow analytics, PostHog stores a browser identifier in local storage and a first-party
cookie to connect those events across visits. Page-speed measurements are recorded only
if you allow analytics: how quickly each page shows its content and responds to input,
and how much its layout shifts. Your IP address is part of the network request to
PostHog.

Allowing analytics also enables PostHog session replay, which records the public page
content and interactions such as clicks and scrolling. Input values are masked, and the
search dialog is excluded. Console logs, network headers, and request and response
bodies are not recorded. Query strings and URL fragments are removed from recorded
navigation and network URLs. Replay stays disabled until you allow analytics. If you
allowed analytics before session replay was introduced, the notice asks you to choose
again before enabling recordings; previous refusals remain in effect.

Choose **No thanks** in the analytics notice to stop PostHog events and replay, or use
**Analytics settings** at the bottom of any page to change your choice later. Changing
your choice affects future events and recordings; it does not erase data already sent.

The website does not send search terms to PostHog. Public documentation, including code
snippets and installation commands, can appear in replays. Your choice here covers this
website only: the Agentty tools you run do not read it. From v0.26.0, the Agentty app
sends nothing to PostHog.
