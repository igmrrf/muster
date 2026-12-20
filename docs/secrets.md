# Secrets and credentials

Muster never writes a token, API key or OAuth secret to `config.toml`, SQLite, logs or
`--json` output. Release builds keep every credential in the macOS Keychain. AI keys can also
come from environment variables.

## Where each credential lives

All items are generic passwords in your login keychain, with service **`muster`**. The
account name of each item is its key:

| Integration | Keychain key | Stored by | What it holds |
|-------------|--------------|-----------|---------------|
| Google Calendar | `google_<account>_token` | `muster auth google <account>` | Refresh token plus your OAuth client id and secret |
| GitHub | `github_<account>_token` | `muster auth github <account>` | Personal access token (or the token `gh` gave Muster) |
| Linear | `linear_<account>_token` | `muster auth linear <account>` | Personal API key |
| Jira (API token modes) | `atlassian_<account>_token` | `muster auth jira <account>` | Scoped or classic API token |
| Jira (`oauth_3lo`) | `atlassian_<account>_oauth` | `muster auth jira <account> --client-id …` | Your app's client id and secret |
| Jira (`oauth_3lo`) | `atlassian_<account>_token` | same | Rotating refresh token |
| AI provider | `ai_<provider>_api_key` | `muster auth ai <provider>` | API key |
| ICS subscription | none | | No credential. The URL stays in `config.toml`. |

`<account>` is the id in `[integrations.<provider>.accounts.<account>]` (for example `work`).
`<provider>` is an AI provider id such as `anthropic` or a custom `[ai.providers.<id>]` id.

A `muster auth` command that takes a key, token or client secret reads it from stdin with echo
off on a terminal, checks it with the provider when it can, and stores it only after the check
passes. Pipe the value in for scripts, for example `printf %s "$KEY" | muster auth linear work`.
Not every sign-in reads a secret this way:

- `muster auth google` signs in through the browser; the OAuth client comes from
  `--client-json`, the account's `client_json`, or the copy already in the Keychain.
- Jira `oauth_3lo` reads only your app's client secret from stdin, then signs in through the
  browser.
- `muster auth github` for the `default` account reuses the token of a signed-in `gh` CLI
  when it can, and asks for a token on stdin only when it cannot. Other GitHub accounts always
  read the token from stdin.

## AI keys from environment variables

Each AI preset also reads an environment variable, which wins over the Keychain item:

| Provider | Variable |
|----------|----------|
| `anthropic` | `ANTHROPIC_API_KEY` |
| `openai` | `OPENAI_API_KEY` |
| `gemini` | `GEMINI_API_KEY` |
| `xai` | `XAI_API_KEY` |
| `deepseek` | `DEEPSEEK_API_KEY` |
| `openrouter` | `OPENROUTER_API_KEY` |
| custom | the name in `[ai.providers.<id>] api_key_env` |

Integrations (Google, GitHub, Linear, Jira) read only the Keychain. `GH_TOKEN` and
`GITHUB_TOKEN` are not read by Muster; `muster auth github` asks `gh auth token`, which may use
them.

## Check what is stored

```sh
muster auth status   # every configured account: key name, present or missing, last auth state
muster auth ai       # every AI provider: env var, Keychain, not required, or none
muster doctor        # the same, plus the secret store and environment checks
```

None of these print a secret value. To look at an item yourself, open Keychain Access and
search for `muster`, or ask `security` (this prints the item's attributes, not the secret):

```sh
security find-generic-password -s muster -a github_work_token
```

## Rotate, re-authorise or remove

- **Rotate or re-authorise:** run the same `muster auth …` command again. It replaces the
  stored item. An account marked `auth expired` resumes on its next sync.
- **Remove one credential:** Muster has no sign-out command. Delete the Keychain item:

  ```sh
  security delete-generic-password -s muster -a github_work_token
  ```

  Also revoke the token at the provider (see [Revoke access](#revoke-access-at-the-provider)).
- **Remove an account:** delete its `[integrations.<provider>.accounts.<id>]` table, then its
  Keychain item.

The next sync reads the Keychain again, so a change applies without restarting the daemon or
the TUI.

## Keychain access prompts

macOS ties a Keychain item to the program that created it. Release binaries are ad-hoc signed,
so after you upgrade Muster, macOS can ask whether `muster` may use an item in your keychain.
Choose **Always Allow**. If background syncs fail after an upgrade, run `muster sync` once in a
terminal and answer the prompt there.

## Revoke access at the provider

| Provider | Where |
|----------|-------|
| Google | <https://myaccount.google.com/connections> (third-party connections), or delete the OAuth client in Google Cloud Console |
| GitHub | <https://github.com/settings/tokens> (classic) or <https://github.com/settings/personal-access-tokens> (fine-grained); for `gh`, `gh auth logout` |
| Linear | Settings → Account → Security & Access → Personal API keys |
| Jira API tokens | <https://id.atlassian.com/manage-profile/security/api-tokens> |
| Jira OAuth app | <https://id.atlassian.com/manage-profile/apps>, or delete the app in the Developer Console |
| AI providers | The API keys page of the provider's console |

## Keep `config.toml` private

`config.toml` holds no credentials, with one exception: a private ICS link (`url`) is a secret
URL. Keep the file readable only by you, and leave it out of public dotfile repositories:

```sh
chmod 600 ~/.config/muster/config.toml
```

Muster rejects an account table that contains `token`, `api_key`, `apikey`, `password`,
`secret`, `client_secret`, `access_token` or any key ending in `_token`. The error names the
Keychain item to use instead and never echoes the value.

## Development builds

Builds with `--features dev-fixtures` (never shipped) do not use the Keychain unless you ask
for it. `MUSTER_SECRET_STORE` selects the store:

| Value | Store |
|-------|-------|
| unset | Empty in-memory store; nothing persists |
| `file:<path>` | A JSON file (owner-only permissions), shared by every process that uses the same path |
| `memory` | In-memory store |
| `keychain` | The real Keychain |

Release builds ignore `MUSTER_SECRET_STORE` and always use the Keychain. Never point a
development build at real credentials in a file store.
