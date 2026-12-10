# PRD 02: Sandbox and egress proxy for secrets

## Scope
- Bash commands run in a sandbox: a container (Docker/Podman) or Landlock + namespaces on Linux, with only the workdir mounted writable.
- Sandbox network: only toward a local HTTP(S) proxy.
- The sandbox sees only **fake tokens** (`LEAN_SECRET_<NAME>`). The proxy replaces the token with the real value
  on the domains allowed for that secret, and refuses the rest. The real value never appears in the sandbox, the journal or the model's context.
- The Anthropic key stays on the host side (the loop calls the API, not the sandbox).
