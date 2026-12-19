# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

PaleDove is an IDC panel for selling and managing Proxmox VE instances: LXC NAT, KVM NAT and KVM with a dedicated IPv4:

- `server` – Rust backend built on **Axum 0.8 + Tokio + SQLx 0.8** (pure-Rust TLS via `rustls` + `ring`, zero OpenSSL), supporting both PostgreSQL (`_prisma_migrations` compatible) and SQLite (`server/data/dev.db`), plus Redis or in-process `memory://` KV/queue (`data/memory-redis.json`).
- `web` – React 19, Rsbuild, Base UI, Tailwind v4 and TanStack Query (pnpm 10, Node ≥ 22.12). Shared DTO types, enums and browser helpers live in `web/src/shared/`.
- `agent` – the host agent (Go, standard library only). It reports live host status to `/api/agent/nodes/report` and handles auto-upgrades, node tests, instance stats, optional IP-based metering, host KSM and smart-routing egresses. KVM and LXC CPU limits are applied by the Rust server via PVE cpulimit and cpuunits. Entry point `cmd/paledove-agent`; one package per feature under `internal/`. Production uses `AGENT_RELEASE_REPOSITORY` to proxy this project's GitHub `agent-v*` releases through the panel with verified caches; heartbeats only read cached metadata. Without a release repository, `pnpm build:agent` provides local files in `agent/dist/` (`AGENT_DIST`). See `docs/AGENT_RELEASE.md`. Test it with `pnpm test:agent`.

The README (in Chinese) is the feature and deployment reference.

## Commands

```bash
pnpm dev                 # Rust server (cargo run) + web (rsbuild, :5180, proxies /api to API_URL or 127.0.0.1:3000)
pnpm typecheck           # web tsc --noEmit + server cargo check
pnpm test                # Rust unit & integration tests (cargo test --manifest-path server/Cargo.toml)
cd server && cargo test -- --nocapture                # run Rust tests directly
pnpm db:migrate          # SQLite schema init / PostgreSQL migrations (migrations/)
pnpm db:deploy           # release binary migrate (SQLite or PostgreSQL)
pnpm db:seed             # admin user + default images (SEED_DEMO=true adds mock nodes/plans)
pnpm db:init-admin       # create initial admin if no admin exists
pnpm i18n:tw             # regenerate zh-TW dictionaries (web/src/i18n/zh-TW.ts + server/locales/zh-TW.json) from zh-CN via OpenCC
pnpm build               # web (web/dist) then server (cargo build --release → server/target/release/paledove-server)
pnpm start               # run release Rust server serving web/dist and /api
pnpm build:agent:release # build standalone GitHub Agent release assets (requires Go)
```

### Local development without PostgreSQL or Redis

Copy `server/.env.example` to `server/.env`. It defaults to development mode, SQLite, memory Redis, HTTP cookies and mock demo data:

- `DATABASE_URL=file:./data/dev.db` switches the server to SQLite (`src/db/mod.rs`, `sql/sqlite_init.sql`).
- `REDIS_URL=memory://` switches to an in-process Redis replacement (`src/kv/mod.rs`), persisted to `data/memory-redis.json`.

Docker reads the root `.env` (copy `.env.example`) and uses external PostgreSQL/Redis. Local Rust server runs in `server/` and reads `server/.env`. Keep existing secrets and local databases when adjusting configuration.

Docker startup runs `paledove-server migrate` and `paledove-server init-admin` before `paledove-server start`. `services/admin_init.rs` creates the first administrator from environment variables only when the database has no administrators. If any administrator exists, it skips all credential validation and comparison and leaves the account unchanged.

Mock nodes:

- A node whose endpoint is `mock://<name>` uses `src/pve/mock.rs`.
- Instance state is kept in KV/Redis and metrics are simulated, so you can exercise every flow without a real Proxmox VE host.

## Schema changes

1. Update `server/sql/sqlite_init.sql` (for SQLite) and add a PostgreSQL migration at `server/migrations/<yyyymmddhhmmss>_<name>/migration.sql` (recorded in `_prisma_migrations` for full compatibility).
2. Run `pnpm db:migrate`.

Additive changes are safe to apply. Get the user's explicit consent before any migration that drops or alters data.

## Server architecture (`server/src`)

**Wiring**

- `main.rs` parses CLI subcommands (`start` default, `migrate`, `seed`, `init-admin`), initializes `AppConfig`, `Db`, `KvStore`, `AppState`, starts the Tokio task worker & cron scheduler (`jobs/mod.rs`) when `RUN_WORKER=true`, and serves the Axum router (`routes/mod.rs`) when `RUN_API=true`.
- `middleware/mod.rs` handles locale resolution, sessions (`pd_sid` SHA-256 in Redis/KV), API tokens (`pd_`), CSRF (`x-requested-with`), maintenance gating, and security headers.
- `routes/mod.rs` merges all `/api/...` route modules, `/themes/{short}/{*sub_path}`, `/__builtin`, and the SPA/custom-theme fallback serving `WEB_DIST`.

**Routes** (`routes/`, admin routes under `routes/admin/`)

- Extractors (`AuthUser`, `ConsoleUser`, `AdminUser`, `OwnSessionUser`, `ReqCtx`) guard routes and enforce role boundaries (`ConsoleUser` blocks admins from user-only console features unless impersonating).
- `instances.rs` mounts shared detail subroutes for both `/api/instances` and `/api/admin/instances`.

**Errors**

- Return `AppError` (`bad_request`, `not_found`, `conflict`, `forbidden`, `payment_required`, `unauthorized`) from `src/error.rs`, serialized as `{ error, message, details }`.

**i18n (server)**

- User-facing messages live in `server/locales/{zh-CN,zh-TW,en}.json` and are embedded at compile time via `src/i18n.rs`.
- `zh-TW.json` is generated by `pnpm i18n:tw`, so never hand-edit it.
- Background jobs run in the locale of the instance owner via task-local `run_with_locale`.

**Business logic**

- Business logic lives in `src/services/`; routes stay thin (`billing`, `operations`, `payments/`, `lifecycle`, `metrics`, `caddy`, `agent/`, `mailer`, `realname`, `node_ops`, `serializers`, `themes`, `market`, `night_market`, etc.).
- Shell templates live in `server/templates/` and are read fresh on every download. Deploy `templates/` alongside the binary.

**Proxmox VE**

- `PveRegistry` (`src/pve/mod.rs`) returns a cached `HttpPveClient` or `MockPveClient` per node (`mock://` endpoints).
- `HttpPveClient` authenticates with PVE API tokens (`PVEAPIToken=...`) and pins the server's TLS SHA-256 fingerprint using pure-Rust `rustls` + `ring`.
- Panel client certificates for Caddy mTLS live in `server/certs/panel/` (`PANEL_CERT_DIR`).

**Tasks**

- Instance operations create a `Task` row and notify the Tokio worker channel (`src/jobs/mod.rs`), with a periodic DB `QUEUED` sweep for multi-process API/Worker deployments.
- Operations on the same instance are serialized with a distributed KV/Redis lock (`inst-exec:{id}`).
- Interrupted `RUNNING` tasks are recovered on startup.

**Secrets**

- `src/crypto.rs` encrypts root passwords and gateway secrets with AES-256-GCM (`v1:<iv>:<tag>:<ct>`), derived via HKDF-SHA256 from `APP_SECRET` with `KEY_SALT = b"inculark"` and `KEY_INFO = b"secret-encryption"`. **Never change the salt, info, or `APP_SECRET`**: existing ciphertext would become unreadable.

**Tests**

- Unit tests live in `src/` and integration tests in `server/tests/integration.rs`.
- Integration tests run against a temporary SQLite database, ephemeral `memory://` KV, and `mock://` PVE nodes using `tower::ServiceExt::oneshot`, plus a non-destructive read/decrypt compatibility check against a temporary copy of `server/data/dev.db`.

## Web architecture (`web/src`)

**API calls**

- `lib/api.ts` provides `api.get/post/patch/put/delete`, which prefix `/api`, add `x-requested-with` and throw `ApiError`.
- Data fetching uses TanStack Query; shared queries are in `lib/queries.ts`.

**Routing**

- Routes are declared in `App.tsx` with React Router 7.
- Pages are lazy-loaded through `lib/routes.ts` `loaders`, which the sidebar also uses to preload chunks. Add a page in both places.
- Page folders:
  - `pages/Home.tsx` and `pages/Legal.tsx` – public home and legal/document reading pages;
  - `pages/auth/` – sign-in, password reset and email verification;
  - `pages/console/` – user console, with account and security settings in `account/`, and the balance center, invoice list and invoice detail in `billing/`;
  - `pages/admin/` – admin console, grouped by area: `nodes/`, `instances/`, `catalog/` (products, plans, images), `billing/`, `settings/`;
  - `pages/instance/` – instance detail, shared by user and admin;
  - `pages/tickets/` and `pages/market/` – tickets and the marketplace, shared by user and admin;
  - `layouts/AppShell.tsx` – header, sidebar and maintenance banner.

**UI kit**

- `components/ui/*` contains the UI kit (Base UI wrappers). Notable pieces:
  - `select.tsx` – Select with per-option `description`;
  - `dialog.tsx` – Modal (becomes a bottom sheet on mobile);
  - `misc.tsx` – Switch, SwitchRow, Checkbox, …;
  - `confirm.tsx`;
  - `toaster.tsx`.
- Option pickers should be dropdown `Select`s with a description for each option, not radio cards. This is the user's stated preference.

**Styling**

- Colors come only from the semantic tokens in `styles.css` (for example `text-fg`, `text-fg-3`, `bg-surface-2`, `border-line`). Light and dark themes are both defined there.
- Status colors are used only to express status.

**i18n (web)**

- Dictionaries are in `i18n/zh/{common,user,admin,operations,tickets,instance}.ts` and the matching `i18n/en/*`.
- Simplified Chinese is the source. TypeScript requires the English dictionaries to have the same keys.
- `i18n/zh-TW.ts` is generated. Run `pnpm i18n:tw` after changing any zh text, on both web and server.

**Shared code**

- Put UI shared by multiple pages in `components/` (for example `components/billing/AmountText.tsx`), rather than importing it from another route page.
- Put enums, DTOs and logic used by both sides in `server/src/shared`, and export them from `index.ts`. The frontend accesses these through `web/src/shared/index.ts`. Keep these modules browser-compatible: no database, configuration, secret or Node.js-only imports. Examples: image presets and ordering, and `nodeImageIds` / `nodeAllowsImage`.

**Directory reference**

- `docs/PROJECT_STRUCTURE.md` documents directory ownership, build scripts, generated outputs and local runtime data. Keep it in sync when reorganizing the project.
- Keep `server/`, `web/` and `agent/` at the root, following the reference project's flat application layout. The workspace includes only `server` and `web`; shared code lives inside these applications, and the Go Agent is built separately.
- Docker uses the root `docker-entrypoint.sh`, validation and health checks in `server/scripts/docker/`, and the Node.js test at `server/test/docker.test.mjs` (`pnpm test:docker`).
- Maintenance scripts belong to their owning modules: `agent/scripts/build.mjs` builds the Go Agent, and `server/scripts/gen-zh-tw.mts` generates both applications' Traditional Chinese dictionaries. Root package commands and the Agent workflow invoke these files; there is no root `scripts/` or `shared/` directory.
- Keep historical local database snapshots in `server/data/backups/`, separate from the active database and uploads.

## Project conventions

**Reference project**

- New account, settings, admin and payment features should mirror the reference project **PaleLark** at `D:\项目\Kubernetes`: same code structure, API shapes, wording and UI. Check how it does something before designing it fresh.

**Code style**

- Comments and UI copy are written in Chinese. Match the existing comment density and naming.

**Editing**

- Some files use CRLF line endings. If an exact-match edit fails, check the line endings.
- In scripted edits, avoid `String.prototype.replace` with replacement strings that contain `$`: `$'` and `$&` corrupt the output.

**Real infrastructure**

- The dev database may contain a real host (node 「11」).
- Don't run write operations, token-issuing actions or test saves against real nodes. Use `mock://` nodes for experiments and clean up the test data you create.

**Git push & Docker image release**

- Before every `git push` (whenever the user asks to push), **always ask the user first** whether they want to build/publish a new Docker image version.
- If **no**: push only the branch commits (`git push origin main`), without creating a `v*` tag.
- If **yes**: confirm the target `v*` tag (e.g. `v0.1.0`), push the branch, then create and push that `v*` tag (`git tag vX.Y.Z && git push origin vX.Y.Z`) to trigger `.github/workflows/docker-publish.yml` (multi-arch `linux/amd64` + `linux/arm64` build to `ghcr.io/cameflows/paledove-pve`). Do not bump Agent release tags (`agent-v*`) unless explicitly asked.
