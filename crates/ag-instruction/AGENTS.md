# ag-instruction

The instruction integrity check: the paths, local links, `CLAUDE.md` aliases, and hook
names that a workspace's `AGENTS.md` files and other Markdown instructions name must
exist.

## Boundaries

- Keep the crate free of Git, process, and workspace knowledge. A caller supplies the
  file inventory, the verified path prefixes and root file names, the Markdown file set,
  the hook catalog, and an optional second root.
- Keep the public documentation free of any crate, hook, or path of this workspace, so a
  consumer reads a neutral contract. Examples use placeholder names.
- Keep findings stable: each line is `path:line: message`, in document order, so a
  caller's output does not change between versions.

## Integration

- `xtask check-instructions` is the caller for this repository and holds its
  configuration. Consult `crates/ag-instruction/src/lib.rs` for how another workspace
  calls the check.
