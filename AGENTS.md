# AGENTS.md

Upstream map, layout, commands and pitfalls: `CLAUDE.md`.

## Specs

| Spec | URL | Targets | Code | Update check |
|---|---|---|---|---|
| T3 Code MCP tools (orchestrator MCP) | https://github.com/pingdotgg/t3code/blob/55b977f806d2c55731f7b7b85b34e3b2659b7580/packages/contracts/src/orchestratorMcp.ts | T3 Code `0.1.16-nightly.20261210.6030` (tag `v0.1.16-nightly.20261210.6030` = commit `55b977f806d2c55731f7b7b85b34e3b2659b7580`; `serverInfo` in `schemas/mcp_tools.json`) | `src/pyt3client/models/tools.py` (generated), `schemas/mcp_tools.json`, `scripts/generate_models.py` | https://github.com/pingdotgg/t3code/releases; re-snapshot with `scripts/generate_models.py fetch` |
| T3 Code native WebSocket RPC | https://github.com/pingdotgg/t3code/blob/55b977f806d2c55731f7b7b85b34e3b2659b7580/packages/contracts/src/environment.ts | `ORCHESTRATION_PROTOCOL_VERSION` 2 (`ORCHESTRATION_PROTOCOL` in `src/pyt3client/native/client.py`) | `src/pyt3client/native/` | upstream `packages/contracts/src/environment.ts`, `rpc.ts` (`threadHandoff.*`, `peerLinks.*`), `orchestrationV2.ts`, `peerLink.ts` |
| Model Context Protocol (Streamable HTTP) | https://modelcontextprotocol.io/specification/2025-06-18 | 2025-06-18 (`PROTOCOL_VERSION` in `src/pyt3client/mcp.py`, same as upstream `apps/server/src/peer/PeerMcpClient.ts`) | `src/pyt3client/mcp.py` | upstream `PeerMcpClient.ts` |
