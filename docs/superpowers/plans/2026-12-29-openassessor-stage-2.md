# OpenAssessor stage 2 plan: MCP, REST API and command line

Spec: `docs/superpowers/specs/2026-12-29-openassessor-design.md`. Built on 2026-12-29. The stage 1 rules apply.

Most people will use OpenAssessor this way: an agent over MCP, or an app over REST. It copies CompLocker's shape, so both
connect alike. CompLocker has the same owner: adapt its files instead of writing new ones.

## What people get

One program, `openassessor`. There is no database and nothing to set up first.

| Command                                       | Does                                                                                    |
| --------------------------------------------- | --------------------------------------------------------------------------------------- |
| `openassessor mcp`                            | MCP over stdio, for a local agent. No token                                             |
| `openassessor serve --address 127.0.0.1:7979` | MCP at `/mcp` and REST at `/v1`. Loopback only; needs `--token` or `OPENASSESSOR_TOKEN` |
| `openassessor call <tool> --arguments '{…}'`  | One tool call, printed as JSON                                                          |

| Tool              | REST                       | Arguments           | Returns                               |
| ----------------- | -------------------------- | ------------------- | ------------------------------------- |
| `lookup_property` | `POST /v1/lookup_property` | `LookupRequest`     | `LookupResult`                        |
| `check_coverage`  | `GET /v1/check_coverage`   | `county` or `state` | `Coverage`, for one county or a state |
| `describe_schema` | `GET /v1/describe_schema`  | none                | version, tools, OpenAddresses commit  |

`GET /v1/openapi.json` describes the REST API.

- Every result is a normal reply: no match, not covered and source unavailable are answers, not errors, so an agent can act on
  them. Only a bad request is an error (422, with CompLocker's `problems` list).
- `OPENASSESSOR_PROXY` sets the proxy. It is never an argument, so it does not show in a process list or an agent's settings.

## Layout

| New file                              | Adapted from CompLocker                   | Left out                                                    |
| ------------------------------------- | ----------------------------------------- | ----------------------------------------------------------- |
| `crates/openassessor/src/tools.rs`    | `contract.rs` tool table, `dispatcher.rs` | Settings, writes, callers. Calls are async and need no lock |
| `crates/openassessor/src/mcp.rs`      | `mcp.rs`                                  | Caller identity                                             |
| `crates/openassessor/src/rest.rs`     | `rest.rs`                                 | Settings check. Body limit is 64 KiB                        |
| `crates/openassessor/src/server.rs`   | `server.rs`                               | Nothing: same token, Host and Origin checks                 |
| `crates/openassessor-cli/src/main.rs` | `complocker-cli`                          | Every database command                                      |

`mcp` and `rest` are optional features of the library, off by default, with CompLocker's pinned `rmcp` and `axum`.

## Tasks

- [x] **1. Tool table.** `TOOLS` holds name, description, schemas and method once; `call(&Lookup, tool, &Value) -> ToolReply`. Tests: each tool, unknown tool, bad arguments, and an unavailable source as a normal reply.
- [x] **2. MCP and REST.** Tests: missing or wrong token is 401, foreign Host or Origin is refused, a non-loopback address is refused, and the OpenAPI document lists every tool.
- [x] **3. Command line.** `mcp`, `serve`, `call`. Test: all three ways give the same answer to the same call, as CompLocker's `three_ways.rs` does.
- [x] **4. Guide.** `docs/getting-started.md` with the agent settings, and a README that opens with "Try it with your agent".
- [x] **5. Try it.** Real lookups through each of the three ways, including one source that is down.
