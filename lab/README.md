# Botabot lab: kind + kagent + agentgateway + Entra ID

A local, free-tier setup for running Botabot's kagent sessions through agentgateway, with
Microsoft Entra ID as the identity provider:

```
Botabot ──(Entra sign-in, PKCE)──► token aud = agent app, groups claim
   │
   └─ A2A + Bearer ─► agentgateway (kind) ── JWT check (401) ── group rule (403) ──► kagent k8s-agent
```

| Piece | Version | Notes |
| --- | --- | --- |
| kind node | Kubernetes 1.37.0 | |
| agentgateway | v1.7.0 | `AgentgatewayPolicy` with `jwks.remote.url` and CEL `"<group>" in jwt.groups` |
| kagent | **0.10.6** | 0.x keeps `/api/a2a/{ns}/{agent}/` and ships `k8s-agent`. kagent 1.0 moved to `/agents/{ns}/{name}` with A2A 1.0, Postgres, and gVisor workers; Botabot doesn't speak that yet. |
| Entra | Free tenant | Each agent is a regular app registration. Entra **Agent ID** (blueprints) needs Frontier / Agent 365 licensing. The token shape is the same, so switching later only changes how the agent gets its credential. |

## One-time setup

1. **Docker** (system install):
   `sudo pacman -S docker && sudo systemctl enable --now docker && sudo usermod -aG docker $USER`, then log out and back in.
2. **An Entra tenant**: any free Azure account comes with one. Sign in as its admin.
3. **Anthropic API key** for kagent's model calls (pay-as-you-go; Haiku keeps it to cents):
   `export ANTHROPIC_API_KEY=...`

## Bring it up

```sh
nix develop .#lab
az login --tenant <tenant-id-or-domain> --allow-no-subscriptions

cd lab/tofu && tofu init && tofu apply && cd -   # Entra apps, group, test user → lab/out/
lab/up.sh                                        # kind, agentgateway, kagent, policy, ~/.config/botabot/auth.json
lab/forward.sh                                   # (separate terminal) gateway on http://127.0.0.1:8080
lab/smoke.sh                                     # no token → 401, your token → 200
```

Then `cargo run`:
1. Click **Sign in with Entra ID** in the sidebar. Your browser opens; sign in.
2. Click **+ New**, choose **kagent (A2A)**, set URL `http://127.0.0.1:8080`, agent `kagent/k8s-agent`.
3. Ask it something like "what pods are running in kagent?"

**To see a 403:** sign out in Botabot and sign in as the outsider user. Its name and password are in
`tofu output outsider_upn` and `tofu output -raw outsider_password`. That user isn't in the operators group,
so agentgateway rejects them with 403. For the CLI version, `az login` as the outsider and rerun `lab/smoke.sh`.

## What `lab/tofu` creates (all prefixed `botabot-lab-`)

- **`operators` security group**, with you as a member. agentgateway only allows this group.
- **`agent-k8s`** API app: scope `access_as_user`, v2 tokens, `groups` claim. Tokens Botabot sends to
  the gateway are issued to this app (`aud` = its client ID). It also has a client secret and admin-consented
  permission to call `whoami-api`, ready for the OBO phase.
- **`whoami-api`**: a downstream API for the OBO demo (phase 2).
- **`botabot`**: public client, loopback redirect, admin consent for `openid profile offline_access`
  and the agent scope. The Azure CLI is pre-authorized on the agent API so `smoke.sh` can mint tokens.
- **`outsider`** user: not in the group, for the 403 test.

The generated files in `lab/out/` are git-ignored. `agent-secrets.env` is mode 0600.

## Teardown

```sh
lab/down.sh                     # delete the kind cluster
cd lab/tofu && tofu destroy     # delete the Entra objects
```

## Not verified yet

- The values keys `providers.anthropic.apiKey` and `providers.anthropic.model` are from kagent's
  0.x docs. If `up.sh` rejects the model, set `KAGENT_MODEL=` or drop that `--set`.
- `lab/forward.sh` uses the documented port-forward. A fixed NodePort through
  `AgentgatewayParameters` would remove the extra terminal, but agentgateway's docs have no example of it.

## Next phases

1. **OBO to a downstream API:** set `preserveToken: true` on the policy so kagent receives the user's token,
   then have the agent (or agentgateway's `backendAuth.oauthTokenExchange`, once released) exchange it
   for `whoami-api`. A small whoami MCP server would echo the claims it receives at each hop.
2. **Real Entra Agent ID** when your tenant has it: replace each agent app with a blueprint plus agent
   identity, and swap the client secret for the blueprint's credential.
3. **kagent 1.0** support in Botabot: A2A 1.0 framing and the `/agents/{ns}/{name}` paths.
