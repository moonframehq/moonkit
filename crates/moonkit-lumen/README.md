# moonkit-lumen

Lumen runs a coding agent behind a private ACP stdio connection. Sheprd and
Simple use separate provider profiles and keep their own credentials. The
crate has no application or UI dependencies.

| Build | Capabilities |
| --- | --- |
| Default | Versioned provider requests, responses and events using runtime-free `moonkit-llm` settings |
| `worker` | ACP worker, workspace tools, subagents, recovery and provider management |
| `local` | Worker plus a shared inference process on Unix, with GGUF and Apple Silicon MLX support |

Use the enums re-exported by `protocol` for model status, reasoning effort,
tuning options and auxiliary roles. Their serialized names match version 1
of the private protocol. Unknown choices are rejected when decoding.

## Integrate a helper

Implement `Platform` and call `install` once in the dedicated helper process.
Supply private directories, the initial system message, credential storage and
the application's child process policy. Only advertise a built-in MCP catalog
after checking the entire command, arguments and environment. Omit the override
to discover tools through their servers.

The embedding executable creates its Tokio runtime and picks one entry point.

- `inventory` reads the profile's ACP options without opening a session.
- `run` serves one ACP session. Shut down the runtime before calling
  `Shutdown::finish` so background tasks release their writer handles.
- `run_providers` accepts one private control request. Login callbacks and
  credentials must stay off the ACP channel, logs and shared preferences.
- On Unix, dispatch the private `moltis-local-host` argument to `run_local`
  when building with `local`. The worker launches the current executable
  with this argument and passes the profile on stdin.

Existing clients use `SHEPRD_PROVIDER_PROFILE` (`sheprd` or `simple`),
`moltis` session directories and the original ACP metadata names. Keep these
stable across upgrades. The parent owns permissions, the transcript and process
lifetime. A prepared receipt is only a hint until the final response arrives.

The implementation was extracted from Sheprd under the [Apache License 2.0](SHEPRD-LICENSE).
