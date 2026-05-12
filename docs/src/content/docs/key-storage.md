---
title: Key Storage
---

AgentSwarm separates stable identity from runtime session state. This page documents
where keys are stored today and how to choose a backend.

## Key backends

### File backend (default)

- Stored as protobuf key bytes in the configured path.
- Defaults to `storage.key_path` or `keys/did.pem`.
- Works in all environments and is easiest for local dev.

Example:

```toml
[storage]
key_backend = "file"
key_path = "keys/did.pem"
```

### Keychain backend

- Stores keys in the OS keychain/keyring instead of files.
- Recommended for operators who do not want private key material on disk.
- Configure:

```toml
[storage]
key_backend = "keychain"
keychain_service = "agentswarm"
keychain_account = "agentswarm-node.code-reviewer"
```

Current note: keychain support is evolving; confirm your target platform’s
keychain policy before relying on it in automation.

## Migration and compatibility

- Existing agents can remain on file-backed keys.
- File mode remains the default for compatibility while keychain support matures.
