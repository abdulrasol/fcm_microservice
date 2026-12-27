# Running on Cloudflare

`wrangler.toml` builds the service as the Worker `fcm-service`. One Durable
Object (`FcmService`) runs the router, the data lives in the D1 database
`fcm-db`, and the service account files are stored encrypted in D1.

## Secrets

| Name | Required | Use |
| --- | --- | --- |
| `CREDENTIALS_KEY` | yes | 32 random bytes in base64. Encrypts the service account files. Keep a copy: without it they must be uploaded again. |
| `ADMIN_PROXY_SECRET` | for the dashboard | At least 32 characters. The Subultech admin proxy sends it with the admin's email. |
| `API_KEY`, `SERVICE_API_KEY` | as on the native server | Same meaning as in `.env`. |

Set one with `wrangler secret put <NAME>`.

## Deploy

```sh
wrangler d1 migrations apply DB --remote
wrangler deploy
```

The first deploy answers on `*.workers.dev`. Production stays on the home
server until the Custom Domain `fcm.subultech.top` is moved to the Worker. Use a
Custom Domain, not a Route: the Watt Worker calls that name from the same zone.

## Local run

Put the secrets in `.dev.vars` (ignored by git), then:

```sh
wrangler d1 migrations apply DB --local
wrangler dev --local
```

## Cutover

1. Move the data: devices, app keys, topics, history and users from
   `data/data.db`, and the `device_tokens` of `watt-db`, without duplicates.
2. Upload the service account of each app in the dashboard.
3. Move the Custom Domain. To go back, move it back to the home server.

## Differences from the native server

- A transaction is a D1 batch: reads come before the first write.
- Rate limits and caches live in the Durable Object and reset when it restarts.
- There is no dashboard login or static page: the Subultech admin dashboard
  signs in through the proxy.
