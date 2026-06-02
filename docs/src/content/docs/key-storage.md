---
title: Key Storage
draft: false
---

AgentSwarm separates stable identity from runtime session state. This page documents
where keys are stored today and how to choose a backend.

## Key backends

### Keychain backend

- Stores keys in the OS keychain/keyring instead of files.
- This is the normal operator default for `agentswarm init` on macOS.
- Configure:

Example:

```toml
[storage]
key_backend = "keychain"
keychain_service = "agentswarm"
keychain_account = "agentswarm-node:code-reviewer"
```

Current note: keychain support depends on the target platform keyring. Confirm
the platform policy before relying on it in non-interactive automation.

### File backend

- Stored as protobuf key bytes in the configured path.
- Use only when the keychain is unavailable or an explicit test fixture needs a
  local file.
- `agentswarm init --key-backend file` is the portable fallback.

Example:

```toml
[storage]
key_backend = "file"
key_path = "keys/did.pem"
```

## Migration and compatibility

- Existing agents can remain on file-backed keys.
- File-backed mode remains supported, but new operator identities should prefer
  keychain-backed storage where available.
- Do not commit generated DID key material from either backend.
