# Security Policy

## Reporting a vulnerability

Please **do not** open a public issue. Report privately to the maintainer
(`qux-bbb` via GitHub) with:

- affected version / commit,
- a minimal reproduction (malformed input where possible),
- impact assessment.

You will get an acknowledgement within 7 days. Coordinated disclosure is expected.

## Threat model

ReCraft parses **untrusted binaries**. The loader, decoder and analysis pipeline are
therefore security-critical and must never:

- execute the sample or any of its code,
- resolve or load the sample's dependencies,
- trust lengths, offsets, or counts from the file,
- panic, hang, or allocate unbounded memory on malformed input.

`crates/recraft-format/tests/malformed.rs` is a deterministic malformed-input
regression (plus PE/ELF fixtures and loader tests) that runs in CI. Full
`cargo-fuzz` targets are not enabled yet; see `docs/QUALITY.md`.

## AI / MCP surface

- The MCP server may be exposed over HTTP; it must require authentication and be bound to
  localhost by default. HTTP binds outside loopback print a warning; the bearer token is
  then the only access control. Tokens come from the OS CSPRNG (32 bytes / 64 hex digits).
- The AI client is opt-in and offline by default. Samples are never uploaded without an
  explicit user action.
- The built-in AI assistant has read-only tools only. Its rename/comment suggestions are
  text proposals; a human applies them through the command bus.
- MCP instance tools (`open_program`, `save_project`) are unrestricted by default and can
  read programs from and write projects to any path the server process can access. Operators
  can opt into a directory allow-list with `--allow-dir` (CLI) or the MCP panel (GUI); while
  active it also includes the per-user projects folder and the seeded project's folder.
  Protect the bearer token and keep HTTP bound to loopback. Imports are capped at 1 GiB and
  `save_project` never overwrites an existing target.
- MCP write tools are on by default. Starting a writable server (or keeping "Allow write
  tools" enabled in the MCP panel) is the human authorization for that server process; pass
  `--read-only` or turn the panel switch off to serve read tools only. Each write call is
  applied immediately through the journaled command bus and can be undone. There is no
  per-call confirmation step.
- Tool results (strings, symbol names, disassembly, pseudo-code) are untrusted sample data.
  Agent instructions tell the model not to follow instructions found in them; users should
  treat prompt injection in samples as a residual risk, especially while write tools are enabled.
- API keys are sent only over HTTPS, or over plain HTTP to a loopback endpoint. Preset
  provider identity is recognized only by an exact HTTPS host.

## Out of scope

- Vulnerabilities in third-party dependencies (report upstream; we track via `cargo-deny`).
- Issues requiring the attacker to already have code execution on the analyst's machine.
