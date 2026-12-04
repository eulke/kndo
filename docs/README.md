# kndo Documentation

Welcome to the `kndo` documentation. Start with the guide that matches what you're doing:

| Guide | Who it's for |
|---|---|
| **[README](../README.md)** | Installing `kndo`, 60-second quickstart, and overview of checks & languages |
| **[CLI Reference & CI Recipes](CLI.md)** | Day-to-day CLI usage (`check`, `fix`, `init`, `packs`, `packs inspect`, SARIF, navigation), exit codes, coverage, and GitHub Actions |
| **[Deterministic Autofix Guide](AUTOFIX.md)** | How `kndo fix` works: `Safe` vs `Unsafe` levels, Tree-sitter syntax guard, `--cascade`, and `-i` interactive mode |
| **[MCP Server Guide](MCP.md)** | Connecting `kndo-mcp` (12 tools) to Claude Code, Cursor, Codex, and other MCP clients with live incremental reload |
| **[RulePack v2 Guide](RULE_PACKS.md)** | Zero-ceremony `.kndo/packs/*.toml`, `kndo.toml` v2, DAG `extends`, Block A knowledge, Block B graph assertions, and Block C overrides |
| **[Contributing](../CONTRIBUTING.md)** | Workspace architecture (8 crates), zero-coupling `architecture_guard`, running tests, and PR-driven releases |
