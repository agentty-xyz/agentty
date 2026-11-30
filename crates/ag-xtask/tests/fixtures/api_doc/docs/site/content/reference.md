+++
title = "Reference fixture"
[extra]
api_reference = true
api_constants = [ "crates/demo/src/limits.rs"]
+++

Text outside the blocks is never touched. A request starts at most
8<!--=Limits::MAX_PROBES--> probes, each with a note of at most
2<!--=Limits::NOTE_MAX_BYTES:KiB--> KiB and a body of at most
65,536<!--=Limits::default().bytes--> bytes, and a <!--=--> marker leaves 12 unbound.

| Bound | Value                                     |
| ----- | ----------------------------------------- |
| Notes | 2,048<!--=Limits::NOTE_MAX_BYTES--> bytes |

- Probes: up to 8<!--=Limits::MAX_PROBES-->-probe requests.

## Response

<!-- api-docs:begin fields crates/demo/schema/reference.json (generated: edit the source, not this table) -->

| Field   | Type    | Required |
| ------- | ------- | -------- |
| `probe` | `Probe` | yes      |

<!-- api-docs:end -->

## Probe

<!-- api-docs:begin fields crates/demo/schema/reference.json#Probe (generated: edit the source, not this table) -->

| Field      | Type                       | Required | Description                                                                             |
| ---------- | -------------------------- | -------- | --------------------------------------------------------------------------------------- |
| `name`     | string                     | yes      | Name of the `a\|b` probe, see `Probe::NAME` and [the guide](https://example.com/guide). |
| `kind`     | `Kind`                     | yes      |                                                                                         |
| `count`    | integer or null            | no       | How many probes run; this second line joins the first.                                  |
| `limits`   | map of integer             | no       | Limits by name, already escaped as \<name> and \<b>bold\</b>.                           |
| `children` | array of `Probe` or null   | no       | Child probes, or none.                                                                  |
| `slots`    | array of (`Probe` or null) | no       | Probe slots, each filled or empty.                                                      |
| `parent`   | `Probe` or null            | no       | Parent of a \<name> probe, matched as `<name>`, or a \| pipe.                           |
| `tags`     | array of string            | no       | Tags, each a word, such as `` tick`s `` or `padded`.                                    |

<!-- api-docs:end -->

## Kinds

<!-- api-docs:begin variants crates/demo/schema/reference.json#Kind (generated: edit the source, not this table) -->

| Value        | Description                           |
| ------------ | ------------------------------------- |
| `plain`      | A plain probe.                        |
| `a\|b`       | A probe whose value holds a pipe.     |
| `` tick`s `` | A probe whose value holds a backtick. |

<!-- api-docs:end -->

## Modes

<!-- api-docs:begin variants crates/demo/schema/reference.json#Mode (generated: edit the source, not this table) -->

| Value  |
| ------ |
| `fast` |
| `slow` |
| `off`  |

<!-- api-docs:end -->

## Shapes

<!-- api-docs:begin variants crates/demo/schema/reference.json#Shape (generated: edit the source, not this table) -->

| Value    | Fields   | Description |
| -------- | -------- | ----------- |
| `circle` | `radius` | A circle.   |
| `dot`    |          | A dot.      |

<!-- api-docs:end -->

## Requests

<!-- api-docs:begin requests crates/demo/schema/reference.json#Request omit=reset (generated: edit the source, not this table) -->

| Method  | Required     | Optional | Description       |
| ------- | ------------ | -------- | ----------------- |
| `open`  | `session_id` | `note`   | Opens a session.  |
| `close` | `id`         | `force`  | Closes a session. |

<!-- api-docs:end -->

## Methods

<!-- api-docs:begin methods crates/demo/src/service.rs#Service (generated: edit the source, not this table) -->

| Method         | Parameters                                                                         | Returns       | Errors                                                       | Description                                                |
| -------------- | ---------------------------------------------------------------------------------- | ------------- | ------------------------------------------------------------ | ---------------------------------------------------------- |
| `new`          |                                                                                    | `Self`        |                                                              | Builds a service.                                          |
| `close`        | `&mut self`; `id: u32`                                                             | `()`          |                                                              | Closes the session `id`.                                   |
| `open` (async) | `&self`; `request: request::OpenRequest` with `id: u32` and `note: Option<String>` | `Option<u32>` | `Error`: Rejects an unknown `session_id` or a \<closed> one. | Opens a session, see `request::OpenRequest`. Waits for it. |
| `supports`     | `&self`; `name: &str`                                                              | `bool`        |                                                              | Reports whether `name` is served.                          |

<!-- api-docs:end -->

```markdown
<!-- api-docs:begin variants crates/demo/schema/missing.json (generated: edit the source, not this table) -->
```
