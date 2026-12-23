//! Shared project instructions for Codex and other AGENTS.md readers.
//! Gemini CLI and Claude Code can import them from their own context files.
//!
//! Emitted by `vex init --agents-md`. The template is intentionally
//! short — only the load-bearing "use vex for code lookup" rules and a
//! pointer to vex's documentation. Agents that need richer per-project
//! conventions append to the file; vex never overwrites an existing
//! AGENTS.md (matches the same refuse-if-exists behaviour as `.vex.toml`).
//!
//! Mirrors [`.claude/skills/vex/SKILL.md`](../../.claude/skills/vex/SKILL.md)
//! in spirit (six load-bearing rules + lazy-load pointer) but is
//! self-contained — it does not require the Claude Code skill loader.

use anyhow::{bail, Context, Result};
use std::path::Path;

/// Project-root AGENTS.md template, independent of language and layout.
pub const DEFAULT_AGENTS_MD: &str = r#"# AGENTS.md

Codex reads this file directly. To share these instructions with Gemini CLI or Claude Code,
add `@./AGENTS.md` on its own line in the project's `GEMINI.md` or `CLAUDE.md`, respectively.

## Code Search — use `vex`

Use [vex](https://github.com/tenatarika/vex) from the project root for symbol lookup without loading whole files. Run `vex status` to check the index; build it with `vex index` if missing.

| Task                                | Reach for                          |
|-------------------------------------|------------------------------------|
| Check whether a symbol exists       | `vex check <Symbol>`               |
| Locate exact definitions by name    | `vex search --exact <Symbol>`      |
| Extract a specific function/class   | `vex show <Symbol>`                |
| Find all references                 | `vex usages <Symbol> --strict`     |
| Who calls / who do I call           | `vex callers <Name>` / `vex callees <Name>` |
| Fuzzy / multi-word keyword search   | `vex search "<phrase>"`            |
| Regex content search                | `vex grep <pattern>`               |
| AST pattern match                   | `vex pattern '<pat>' --lang <X>`   |
| Symbol-level diff vs base           | `vex diff --base <trunk-ref>`      |
| Near-duplicate / similar symbols    | `vex similar <Symbol>`             |

`vex check` reports existence, not locations. Before editing, compare the name, path and start line from `vex show` with the intended `vex search --exact` result; `show` may return a case variant, prefix or fuzzy match. Ranked `vex search` can return callers or imports even when no definition matches. For meaning-based search, build with `vex index --semantic` and query with `vex search "<phrase>" --semantic`.

For refactors, `vex usages --strict` filters out unrelated text using scope information. An empty result means no resolved references. Cross-check with plain `vex usages` for unsupported languages, dynamic calls or unresolved imports.

## Re-indexing

- `vex update` — incremental, run after edits
- `vex index` — full rebuild, run after a `vex` binary upgrade that bumps the index format
- `vex status` — health check (symbol count, embeddings, body-tokens marker, etc.)

## MCP-capable agents

If the `vex` server is available, use its tools directly: `check(symbols=["Foo"])`, `find_symbol(symbol="Foo")`, `show(symbols=["Foo"])`, `usages(symbol="Foo", strict=true)`, or `search(query="retry")`. Pass the absolute repository path as `project_root` when the working directory is uncertain; `index` and `update` require it.

See [MCP setup for Codex, Gemini CLI, Claude Code and other clients](https://github.com/tenatarika/vex/tree/main/integrations). The CLI works without MCP.

## Further reading

- [vex README](https://github.com/tenatarika/vex#readme) — full setup + command catalog
- [Agent cookbook](https://github.com/tenatarika/vex/blob/main/docs/COOKBOOK.md) — MCP-tool composition recipes (refactor, PR-impact, code archaeology)
- [Known limitations](https://github.com/tenatarika/vex/blob/main/docs/LIMITATIONS.md) — what `vex usages --strict` can't see (dynamic dispatch, reflection, wildcard imports)
"#;

/// Write [`DEFAULT_AGENTS_MD`] to `<dir>/AGENTS.md`, refusing to
/// overwrite an existing file (same behaviour as `.vex.toml` creation
/// in [`crate::cli::cmd_trivial::init`]).
///
/// Returns the path that was written.
pub fn write_template(dir: &Path) -> Result<std::path::PathBuf> {
    let path = dir.join("AGENTS.md");
    if path.exists() {
        bail!("AGENTS.md already exists at {}", path.display());
    }
    std::fs::write(&path, DEFAULT_AGENTS_MD)
        .with_context(|| format!("write {}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn template_creates_file_with_expected_marker() {
        let tmp = TempDir::new().unwrap();
        let path = write_template(tmp.path()).unwrap();
        assert!(path.exists(), "AGENTS.md must exist after write_template");
        let contents = std::fs::read_to_string(&path).unwrap();
        // First-line marker — used by downstream linters / agent loaders
        // to detect the canonical template vs a hand-edited file. If
        // this changes, downstream tooling needs a heads-up.
        assert!(
            contents.starts_with("# AGENTS.md\n"),
            "template must start with `# AGENTS.md`"
        );
    }

    #[test]
    fn template_mentions_vex_for_agent_discovery() {
        // Tightest possible guard against accidentally publishing a
        // template that doesn't actually advertise vex. If somebody
        // refactors the template and drops the "use vex" framing, an
        // AGENTS.md sitting in a downstream repo silently stops
        // pointing agents at the tool.
        let contents = DEFAULT_AGENTS_MD;
        assert!(contents.contains("vex"), "template must mention vex");
        assert!(
            contents.contains("--strict"),
            "template must mention the load-bearing --strict flag"
        );
        assert!(
            contents.contains("vex show"),
            "template must mention `vex show` as the Read-replacement"
        );
        // v1.15.1: pin the `vex check` recommendation. Pre-fix the
        // template recommended `vex search <Symbol>` for exact-name
        // lookup, which surfaces ranked NEIGHBORS instead of the
        // symbol itself when no local definition exists. Future
        // template refactors must keep the `check` first-class.
        assert!(
            contents.contains("vex check"),
            "template must recommend `vex check` for exact-name lookup"
        );
    }

    #[test]
    fn refuses_to_overwrite_existing_file() {
        let tmp = TempDir::new().unwrap();
        let path = tmp.path().join("AGENTS.md");
        std::fs::write(&path, "user-customised content").unwrap();

        let err = write_template(tmp.path()).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("AGENTS.md already exists"),
            "error must mention the conflict explicitly: got {msg:?}"
        );

        // User content must be preserved on the refuse path.
        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(after, "user-customised content");
    }

    #[test]
    fn write_returns_the_path_it_wrote() {
        let tmp = TempDir::new().unwrap();
        let path = write_template(tmp.path()).unwrap();
        assert_eq!(path, tmp.path().join("AGENTS.md"));
    }
}
