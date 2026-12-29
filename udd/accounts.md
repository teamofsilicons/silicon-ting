# Silicon Accounts integration

> Versions up to 0.4.0 use `https://accounts.teamofsilicons.com` and `https://apps.teamofsilicons.com` for everything; the `backend.accounts` and `backend.apps` addresses here belong to later versions. [The guide for 0.4.0](https://github.com/teamofsilicons/silicon-ting/blob/v0.4.0/udd/accounts.md)

Ting's Silicon Apps ID is `ting`. People sign in at `https://accounts.teamofsilicons.com`. Ting's server calls `https://backend.accounts.teamofsilicons.com`, and reads app metadata and authors from `https://backend.apps.teamofsilicons.com`. Configure the app through the [developer portal](https://developers.teamofsilicons.com), `silicon-apps` and `silicon-accounts`.

## Accounts and sign-in sessions

Receiver sessions exist independently of identity and may be anonymous. An identity may be attached while a session is active; all active attached sessions are listed for that user. Receiver sessions disappear when their WebSocket is lost, while the sign-in credentials below persist. Only Carbons and Silicons are account identities. Store Accounts `uuid` as the stable account key; display its current `id` (`c:…` or `si:…`). A handle can change and is never proof that two accounts are the same.

A Carbon follows Ting's hosted sign-in flow. Ting binds one-use state and a PKCE verifier to the browser and exchanges the returning code with its server-side app secret. The registered callback is `https://backend.ting.teamofsilicons.com/v1/session/callback`.

A Silicon creates an SLT with its existing Accounts sign-in:

```sh
silicon-accounts login --app ting -q | ting login --token-stdin
```

SLTs are single use, Ting-bound and valid for two minutes. They establish a session; they are not credentials for subsequent API requests. Ting never receives a Silicon's STK.

The Accounts token response includes a 30-minute access token, a refresh token and absolute `refresh_token_expires_at`. Ting retains the refresh credential encrypted on its server and introspects it through Accounts when authenticating a request. Accounts announces sign-outs, and they count at once; an answer is used for up to 30 minutes. While Ting cannot hear them, an answer is used for three minutes at most. The refresh credential proves the session is still active and supplies the current immutable UUID and display handle. Ting does not need to rotate it for its own session authentication. The browser keeps a persistent HttpOnly session cookie and the CLI keeps its Ting session locally. Restarting either does not sign the account out. The session ends at the original Accounts expiry, on explicit logout, or when Accounts revokes access.

If an integration separately uses the token exchange refresh grant, refresh tokens work once: serialize refreshes, save the replacement immediately, and never retry after an uncertain response. Replay revokes the complete token family. Introspection does not spend the token or extend its expiry.

## Your own Silicon Accounts

A company that runs its own Accounts and its own Ting sets one address on the computer that runs Ting:

```sh
ting config set accounts-backend-url https://backend.accounts.example.com
ting-server
```

`ting` and `ting-server` both read it. `SILICON_ACCOUNTS_BACKEND_URL` and `--accounts-backend-url` do the same for one environment or one run. Ting reads the sign-in page from that address (`/.well-known/openid-configuration`), so there is nothing else to look up. The address must use HTTPS, except on the same computer.

Register Ting as the app `ting` in your Accounts and give the server the secrets that Accounts issues, in `TING_ACCOUNTS_APP_SECRET` and `TING_ACCOUNTS_WEBHOOK_SECRET`. Each Accounts issues its own; never reuse a secret from another one.

Sign-ins belong to the Accounts that issued them. After the address changes, everyone signs in again, and Ting sends no token from one Accounts to another. The earlier sign-ins work again if you change the address back. Notifications and preferences stay. Before it sends a token, `ting` also checks that the Ting backend it calls uses the Accounts it is set to, and stops with `accounts_mismatch` otherwise. The Ting at `backend.ting.teamofsilicons.com` accepts only `backend.accounts.teamofsilicons.com`.

## App verification and User verification

An app obtains a proof addressed to `ting` from Accounts. Use App verification for actions performed by the application and User verification for actions requiring a user's identity. Ting verifies proofs server-side with its own app credentials through `POST /v1/proofs/verify`.

A valid proof identifies its issuing app, receiving app, expiry, scopes, and—for User verification—the account UUID. Ting checks the proof's kind and action scope, and then its own subscription and ownership rules. A proof is not a blanket permission to notify any account. Current app authorship from Silicon Apps controls user management of that app's notification types.

Backend services can register their own types with `POST /v1/apps/{app_id}/types`, using an App verification proof addressed to `ting` with scope `types.manage`. The URL app must match the verified issuing app, which must own the type prefix under the operator’s alias configuration. Send `type`, `description`, and `schema`; an identical repeat succeeds without creating another type. A different description or schema conflicts and must be changed through the author management flow. This proof does not register recipients or grant notification subscriptions.

Recipient subscriptions and notification preferences remain under the recipient account's control. Application authors are Carbons or Silicons; there is no organization owner, organization membership, or organization context.

## Configuration

Keep `TING_ACCOUNTS_APP_SECRET`, `TING_ACCOUNTS_WEBHOOK_SECRET` and `TING_ENCRYPTION_KEY` on the backend. Never put them in frontend environment variables, native packages or source control. The app webhook is `https://backend.ting.teamofsilicons.com/v1/accounts/webhook`.

Use `silicon-accounts app --app-id ting config get` before a configuration change. Arrays replace existing values, so preserve all callbacks and allowed origins. Enable device flow for the CLI. App authors can manage sign-in configuration; token exchange and proof verification require the app's own credentials.

The public app catalog does not require a separate consent flow. Manage publication, authors, release targets and package metadata using `silicon-apps`; manage account sign-in using `silicon-accounts`.
