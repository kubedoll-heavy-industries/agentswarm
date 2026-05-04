# Security

AgentSwarm is private while incubating. Report security issues through the
Kubedoll Heavy Industries private project channels rather than public issues.

Do not include secrets, local harness keys, `.agentswarm/` state, transcripts
with sensitive repository content, API keys, or provider credentials in issues,
PRs, commits, or CI logs.

The current implementation uses local DID/PeerId-backed identities and stores
local key material under `.agentswarm/keys/`. Treat that directory as secret
local runtime state.
