# Config gallery

Minimal, copy-pasteable `axocoatl.yaml` recipes — one per common use case. These
are YAML + CLI only (no Rust). The Rust `examples/` crates teach library
embedding; this gallery is the on-ramp for `axocoatl validate` and `axocoatl dev`.

Every config here passes `axocoatl validate`. Each file's header comment lists its
prerequisites, run command, and expected output.

| File | Agents | Demonstrates |
| --- | --- | --- |
| [research-pipeline.yaml](research-pipeline.yaml) | 2 | legacy workflow seed → manual Automation DAG |
| [feature-dev.yaml](feature-dev.yaml) | 5 | legacy linear DAG seed (architect → planner → coder → reviewer → docs) |
| [incident-response.yaml](incident-response.yaml) | 2 | Skills that publish events, and first-boot OnEvent Automations that react |
| [local-only.yaml](local-only.yaml) | 2 | Ollama, no API keys, and `sandbox.network: none` for session tools |
| [mcp-tools.yaml](mcp-tools.yaml) | 1 | a single MCP server (stdio transport) |
| [event-webhooks.yaml](event-webhooks.yaml) | 1 | outbound event egress — a signed webhook on a Skill's `DeployFinished` event |
| [e2b-backend.yaml](e2b-backend.yaml) | 1 | daemon-global E2B Cloud backend and template for ordinary Sessions |
| [floo-mcp.yaml](floo-mcp.yaml) | 1 | Floo's remote MCP server (Streamable HTTP) for building and running production web apps |

## Running an example

```sh
# Validate any config without starting the daemon:
axocoatl validate examples/configs/research-pipeline.yaml

# Run one in dev mode (verbose, no daemonization):
axocoatl dev -c examples/configs/research-pipeline.yaml
```

Most examples need a local Ollama (`ollama serve && ollama pull llama3.2`) — no
cloud API key required. The `mcp-tools` example additionally needs `npx` on your
PATH for the filesystem MCP server. The `event-webhooks` example reads
`WEBHOOK_SECRET` from the environment to sign its deliveries. The `floo-mcp`
example reads `FLOO_KEY` from the environment for its Authorization header.

The `local-only` recipe disables Session container networking. That blocks
in-container readiness provisioning and setup downloads: select an image that
already contains Axocoatl's required repository commands. Podman image pulls
are a separate host operation, not Session egress. The E2B recipe selects one
backend and template for the whole daemon; Sessions cannot override it with an
OCI image, and Explore several Ways still requires local Podman.
