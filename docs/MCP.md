# MCP Server Guide (`kndo-mcp`)

`kndo-mcp` is a zero-daemon stdio JSON-RPC [Model Context Protocol](https://modelcontextprotocol.io/) server backed by the exact same `kndo::Workspace` API as the CLI.

- **Automatic live reload.** Before every tool call, `kndo-mcp` computes a fast stat-only fingerprint (`path + size + mtime`) across discovered project files and `.kndo/packs/*.toml`. When an agent edits source files, `kndo.toml`, or local rule packs on disk, the server incrementally refreshes its held `Workspace` via `.kndo/cache/ir-v1.bin` (~15–30 ms warm) — no server restarts required.
- **Deterministic edits in one tool call.** Agents can inspect exact unified diffs with `plan_fixes` and apply syntax-verified edits with `apply_fixes` instead of manually editing dozens of files.

---

## Setup

Install `kndo` + `kndo-mcp` via Homebrew (`brew install eulke/tap/kndo`) or `install.sh`, then add `kndo-mcp` to your MCP client configuration:

### Claude Code

```sh
claude mcp add kndo -- kndo-mcp
```

### Cursor / Windsurf / Generic `mcp.json`

```json
{
  "mcpServers": {
    "kndo": {
      "command": "kndo-mcp",
      "args": []
    }
  }
}
```

If `kndo-mcp` is installed to `~/.local/bin` and your GUI editor doesn't inherit shell `PATH`, pass the absolute path (e.g. `"/Users/you/.local/bin/kndo-mcp"`).

---

## Available Tools (12)

| Tool | Arguments | Purpose |
|---|---|---|
| `check` | `path?`, `only?`, `min_confidence?`, `since?` | Run static analysis checks (supports all 15 checks including `boundary`, `metric`, `pattern`, emitting `{check}/{rule_id}`); says when kndo found no entry point, so only code nothing refers to is reported unused |
| `plan_fixes` | `path?`, `include_unsafe?`, `delete_files?`, `only?`, `since?`, `min_confidence?` | Preview deterministic fixes and unified diff without touching disk |
| `apply_fixes` | `path?`, `include_unsafe?`, `delete_files?`, `only?`, `since?`, `min_confidence?` | Apply the deterministic fixes planned from one analysis, each with the Tree-sitter syntax guard and only with the fixes it depends on, through the same calls as `kndo fix`; a write that fails partway puts back every file it already changed and returns an error naming the file |
| `packs` | `path?` | List built-in rule pack catalog and local `.kndo/packs/*.toml` packs with `[detected]` / `[active]` / `[local]` status |
| `packs_inspect` | `id`, `path?` | Inspect a built-in or local rule pack (DAG inheritance chain, origin, and rules summary) |
| `health` | `path?` | File/symbol counts, the files reached from an entry point (`live_files`), dead-code totals, cycles, and resolution accuracy |
| `find` | `query`, `path?`, `kind?`, `limit?` | Search files and symbols by name |
| `describe` | `selector`, `path?` | Inspect one file or symbol (`path`, `path#name`, `path#Owner.name`) |
| `uses` | `selector`, `path?` | Direct outgoing dependencies of a file or symbol |
| `used_by` | `selector`, `path?` | Direct incoming callers/references to a file or symbol |
| `trace` | `from`, `to`, `path?` | Shortest dependency path between two selectors |
| `impact` | `selector`, `path?` | Transitive blast radius before refactoring or deleting code |

---

## Recommended Agent Workflows

1. **Before refactoring or deleting a symbol:** call `used_by` and `impact` to see every caller and transitively affected file without grepping blindly.
2. **After implementing a feature:** call `check` with `since: "main"` and `min_confidence: "probable"` (or `only: "boundary,metric,pattern"` for architecture checks) to verify you introduced zero dead code, cycles, phantom dependencies, or rule violations.
3. **Inspecting project conventions:** call `packs` and `packs_inspect` to discover which built-in and `.kndo/packs/*.toml` rules are active before adding new modules.
4. **Cleaning up dead code safely:** call `plan_fixes` to review the exact unified diff, then call `apply_fixes` — `kndo-mcp` verifies syntax with Tree-sitter and invalidates its workspace cache automatically.
