+++
title = "Reference fixture"
[extra]
api_reference = true
api_constants = [ "crates/demo/src/limits.rs"]
+++

Text without a marker is never touched. A request starts at most
8<!--=Limits::MAX_PROBES--> probes, each with a note of at most
2<!--=Limits::NOTE_MAX_BYTES:KiB--> KiB and a body of at most
65,536<!--=Limits::default().bytes--> bytes, and a <!--=--> marker leaves 12 unbound.

| Bound | Value                                     |
| ----- | ----------------------------------------- |
| Notes | 2,048<!--=Limits::NOTE_MAX_BYTES--> bytes |

- Probes: up to 8<!--=Limits::MAX_PROBES-->-probe requests.

```markdown
6<!--=Limits::MAX_PROBES--> probes
```
