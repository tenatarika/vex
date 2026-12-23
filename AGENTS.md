# Working on vex

This is the Rust source for two executables. The `vex-search` package builds
`vex`; `vex-search-mcp` builds `vex-mcp`, a stdio server that launches the CLI.
Neither requires a specific AI provider. For using vex in another repository,
see [client setup](integrations/README.md) and the [cookbook](docs/COOKBOOK.md).

## Develop and verify

- Build from the workspace root with `cargo build --locked --workspace`.
  Use the binaries in `target/debug` to test local edits, not a global install.
  Point `VEX_BIN` at the absolute path of the matching CLI when testing MCP.
- For NVIDIA, use `cargo build --locked --release --workspace --features gpu-cuda`
  and run the resulting `vex gpu cuda`. A successful build alone does not
  verify runtime acceleration. See [GPU support](docs/GPU_SUPPORT.md).
- Run `cargo test --locked -p vex-search-mcp` for MCP changes. For the full
  checks, see [Contributing](CONTRIBUTING.md#quality-gates-ci-mirrors-these).

## Keep client guidance in sync

- Compare `vex --help` and MCP `tools/list` rather than inferring tool names
  or arguments from CLI flags. Check [descriptors](crates/vex-mcp/src/descriptors.rs)
  and [argument translation](crates/vex-mcp/src/tools/) together. For example,
  `show` takes `symbols` (an array), while `usages` takes one `symbol`.
- When changing the interface, check the [schema](docs/MCP-SCHEMA.md),
  [agent template](src/integrations/agents_md.rs), [CLI reference](.claude/skills/vex/SKILL.md)
  and [client snippets](integrations/). Keep examples usable without a
  client-specific tool prefix or a hard-coded checkout.
- For a smoke test, call `capabilities` without an index, then `index` and
  `search` with an absolute `project_root` pointing to a small test project.
  A user-wide server should work for a second project without reinstallation.
