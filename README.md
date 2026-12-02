# Minerva Mint

[![Rust](https://img.shields.io/badge/rust-2021-orange.svg)](https://www.rust-lang.org/)
[![License: AGPL-3.0](https://img.shields.io/badge/License-AGPL--3.0-blue.svg)](LICENSE)

**Ark-backed Cashu mint** — Chaumian ecash where issued tokens are backed by
[Ark](https://ark-protocol.org) VTXOs instead of Lightning channel liquidity.
Users get Cashu-style privacy; backing sits in unilateral-exit-capable VTXOs
rather than a hot Lightning node.

> **⚠️ Legal notice**
>
> Operating a mint may constitute regulated financial activity in many
> jurisdictions. This is **experimental software** with **no warranty**.
> See [docs/DISCLAIMER.md](docs/DISCLAIMER.md) before deploying for others.

> **Status: active scaffold.** Default dev mode uses mock ASP + mock BDHKE.
> Production-shaped paths are wired: **barkd** and **Arkade** ASP clients,
> **cdk-signatory** remote signing, optional **exit auto-claim**, and **live
> melt payout** when `ark.backend = barkd`. `/v1/info` pubkey metadata remains
> scaffolded.

## Why this exists

Most Cashu mints today custody bitcoin in Lightning — channel management,
liquidity balancing, and node uptime become the operator's problem. Minerva
Mint explores a different backing model:

| Layer | Role |
| ----- | ---- |
| **Cashu** | Chaumian ecash (NUT HTTP API, blind signatures) |
| **Ark VTXOs** | Off-chain UTXOs with unilateral exit to L1 |
| **Bitcoin Core** | Chain truth, fee estimation, exit broadcast |
| **Transparency** | PoL + PoR + OpenTimestamps — inflation detectable, not invisible |

The goal is **freedom-tech infrastructure**: ecash issuance and redemption
where no single vendor controls the full stack — open protocols, auditable
liabilities, and an exit path that does not depend on the mint staying online.

## Architecture

```
┌─────────────┐     ┌──────────────────────────┐     ┌─────────────┐
│ Cashu       │────▶│  Minerva Mint (Rust)     │────▶│ Ark ASP     │
│ wallet      │     │  · NUT API (axum)        │     │             │
└─────────────┘     │  · SignatoryPolicy       │     └─────────────┘
                    │  · VTXO inventory (SQL)  │
                    │  · PoL ledger + OTS      │
                    └────────────┬─────────────┘
                                 │
                    ┌────────────┴─────────────┐
                    │  Bitcoin Core (your node) │
                    │  sync · fees · broadcast  │
                    └──────────────────────────┘
```

### Token lifecycle

1. **Mint** — User pays (bolt11 via ASP) → mint issues blinded tokens → batch
   mapped to a backing VTXO. Auto-boards sats when free reserve is low.
2. **Swap** — Standard Cashu refresh; no Ark interaction.
3. **Melt** — Proofs burned → payout through ASP (LN or Ark offboarding).
4. **Refresh** — Scheduler rolls VTXOs before expiry; mappings updated atomically.
5. **Exit** — `POST /ark/exit` broadcasts unilateral exit txs if the ASP fails.

Details: [docs/trust-model.md](docs/trust-model.md)

## Quick start

Requirements: Rust stable, SQLite (bundled via `rusqlite`).

```bash
git clone https://github.com/Z0rlord/minervamnt.git
cd minervamnt

cp .env.example .env   # set secrets locally — never commit .env
cargo build
cargo test             # unit + HTTP integration tests
cargo run              # listens on 0.0.0.0:3338 by default
```

Smoke test:

```bash
curl -s localhost:3338/health | jq
curl -s localhost:3338/v1/info | jq
curl -s localhost:3338/transparency/summary | jq
```

Out of the box the mint uses a **deterministic mock ASP** — no external
services required for development.

## Configuration

Non-secret defaults live in `config.toml`. Secrets and overrides use
environment variables (see `.env.example`).

| Section | Keys | Purpose |
| ------- | ---- | ------- |
| `[mint]` | `name`, `url`, `description` | Identity on `/v1/info` |
| `[server]` | `host`, `port` | HTTP bind address |
| `[ark]` | `backend`, `server_url`, `barkd_url` / `wallet_url`, exit claim | ASP + wallet daemon |
| `[signatory]` | `backend`, `url` | BDHKE signing (mock / remote / local) |
| `[bitcoin]` | `rpc_url` (+ env user/password) | Your Bitcoin Core RPC |
| `[liquidity]` | reserve / board thresholds | VTXO sizing policy |
| `[database]` | `path` | SQLite file location |
| `[trust]` | `vtxo_verify_mode`, `pol_enabled`, … | Verification & PoL |
| `[trust.ots]` | `enabled`, `calendar_urls` | OpenTimestamps stamping |
| `[melt]` | `backend` | Melt payout: `inherit`, `mock`, or `barkd` |
| `[auth]` | `enabled`, `openid_discovery`, `issuer`, `jwks_json`, `protected_endpoints` | NUT-21 clear auth (off by default) |

Common env vars: `BITCOIN_RPC_URL`, `BITCOIN_RPC_USER`, `BITCOIN_RPC_PASSWORD`,
`MINERVA_CONFIG`, `MINERVA_MINT_URL`, `RUST_LOG`.

**Your infrastructure, your rules.** Run Bitcoin Core on any host you control
(home server, VPS, colo). Reach it however you prefer — localhost, VPN, SSH
tunnel, or private network. The mint only needs a standard JSON-RPC endpoint.

## API

### Cashu (NUT)

| Method | Path | NUT |
| ------ | ---- | --- |
| GET | `/v1/info` | NUT-06 |
| GET | `/v1/keys`, `/v1/keys/{keyset_id}` | NUT-01 |
| GET | `/v1/keysets` | NUT-02 |
| POST | `/v1/mint/quote/bolt11` | NUT-04 |
| GET | `/v1/mint/quote/bolt11/{quote_id}` | NUT-04 |
| POST | `/v1/mint/bolt11` | NUT-04 |
| POST | `/v1/melt/quote/bolt11` | NUT-05 |
| GET | `/v1/melt/quote/bolt11/{quote_id}` | NUT-05, NUT-08 change recovery |
| POST | `/v1/melt/bolt11` | NUT-05, NUT-08 change |
| POST | `/v1/swap` | NUT-03 |
| POST | `/v1/checkstate` | NUT-07 |
| POST | `/v1/mint/quote/bolt12` | NUT-25 (mock ASP only) |
| GET | `/v1/mint/quote/bolt12/{quote_id}` | NUT-25 (mock ASP only) |
| POST | `/v1/mint/bolt12` | NUT-25, NUT-20 signature mandatory |
| POST | `/v1/melt/quote/bolt12` | NUT-25 (mock ASP only) |
| GET | `/v1/melt/quote/bolt12/{quote_id}` | NUT-25 (mock ASP only) |
| POST | `/v1/melt/bolt12` | NUT-25 (mock ASP only) |
| GET | `/v1/ws` | NUT-17 websocket state notifications |

**Supported NUTs:** 01, 02, 03, 04, 05, 06, 07, 08, 12 (conditional), 15
(mock ASP only), 17, 20, 21 (opt-in), 25 (mock ASP only).
**Not implemented:** NUT-10/11 (spending conditions and P2PK), NUT-13
(deterministic secrets, wallet side). NUT-18 (payment requests) is a
wallet-side NUT with no mint surface, so there is nothing to implement
here. `/v1/info` advertises each NUT only when the active backend can serve
it: 15 and the bolt12 methods under 4/5 only on the mock ASP, 12 only with
real signing, 21 only when `[auth] enabled = true`.

NUT-07 reports `UNSPENT`, `PENDING` (reserved by an in-flight melt) or
`SPENT` for each `Y = hash_to_curve(secret)`. It is read-only and keyed by
the Y stored with each spent secret; older databases are backfilled on
startup. It reports no witness data.

NUT-12 attaches a DLEQ proof (`dleq: {e, s}`) to each blind signature so a
wallet can verify it offline against the keyset public key. It is produced
by the `local` signatory (dev) and passed through when a `remote`
cdk-signatory returns one. The default `mock` signatory has no real curve
signatures, so it omits DLEQ and `/v1/info` reports NUT-12 as unsupported.
The `remote` pass-through is not tested against a live cdk-signatory.
Proof-side DLEQ (wallets sending `dleq` on proofs) is accepted and ignored.

NUT-15 multi-path payments: a bolt11 melt quote may carry
`options: {"mpp": {"amount": <msat>}}` to pay only part of an invoice as
one leg of an MPP. The mint then quotes and pays that partial amount
(rounded up to whole sats) instead of the full invoice. Only the mock ASP
can honor partial payments, so the option is refused on live payout
backends and `/v1/info` advertises NUT-15 only for the mock ASP.

NUT-17 exposes `/v1/ws`, a JSON-RPC websocket where wallets subscribe to
`bolt11_mint_quote`, `bolt11_melt_quote`, `bolt12_mint_quote`,
`bolt12_melt_quote` or `proof_state` updates for specific quote ids / `Y`
values. The mint sends the current state immediately on subscribe, then
pushes every later transition.

NUT-20 signed quotes: a mint quote requested with a locking `pubkey`
(33-byte compressed secp256k1 key, hex) can only be minted with a BIP-340
Schnorr `signature` over `SHA-256(msg_to_sign)` of the quote id and the
outputs, per the spec's `msg_to_sign` construction. Unsigned mints of a
locked quote fail with code 20008; a malformed pubkey fails the quote
request with 20009. For bolt12 quotes (NUT-25) the lock and signature are
mandatory.

NUT-21 clear auth is opt-in via `[auth]`. When enabled, requests to the
configured `protected_endpoints` must carry a `Clear-auth: <CAT>` header
whose CAT is a JWT access token from the configured OpenID Connect service
(ES256 or RS256, verified against its JWKS; expiry and issuer checked).
Missing tokens get 401 code 30001, invalid ones 30002. Paths ending in `*`
are prefix matches. `jwks_json` accepts an inline JWKS for static-key
deployments and tests. The mint stays usable without auth: nothing is
protected until an operator lists it.

NUT-25 adds the bolt12 flows above. Mint quotes require an amount and the
NUT-20 locking `pubkey`, and report `amount_paid`, `amount_issued` and
`updated_at`. Melt quotes take a bolt12 offer in `request`; the mock offer
is amountless, so the amount must come from
`options.amountless.amount_msat`. Both flows only exist on the mock ASP —
there is no real LN offer support yet — and `/v1/info` says so.

NUT-08 change returns unused fee reserve through wallet-supplied blank
outputs and can be recovered from the melt quote endpoint after a lost
response. Returns are limited by the supplied outputs. The charged payout
fee is capped at the reserve; when the backend cannot report the actual
fee, the mint charges zero and absorbs that cost.

### Ark extensions

| Method | Path | Purpose |
| ------ | ---- | ------- |
| GET | `/ark/vtxo/{token_id}` | Backing VTXO for an issuance batch |
| POST | `/ark/exit` | Unilateral exit for a token's VTXO |
| GET | `/ark/refresh/status` | Refresh queue and expiry horizon |

### Transparency & operations

| Method | Path | Purpose |
| ------ | ---- | ------- |
| GET | `/transparency/summary` | Ecash vs VTXO backing, PoL/OTS status |
| GET | `/v1/pol/status` | Current PoL epoch totals |
| GET | `/v1/pol/roots/{keyset_id}` | Closed epoch Merkle roots |
| GET | `/v1/pol/ots/{epoch_day}` | OpenTimestamps proof for an epoch |
| GET | `/v1/receipts/{quote_id}` | Signed receipts for a mint or melt quote |
| GET | `/health` | ASP connectivity, reserve, optional Bitcoin sync |

## Trust model (summary)

Minerva implements **dual attestation**:

- **Proof of Liabilities (PoL)** — every mint and melt logged; daily epochs with
  chained Merkle roots, anchored via [OpenTimestamps](https://opentimestamps.org/).
- **Proof of Reserves (PoR)** — outstanding ecash reconciled against allocated
  VTXO msat (`GET /transparency/summary`).
- **Signatory policy** — blind signing gated on paid quote + VTXO allocation.
- **V-PACK verification** — structural checks on boarded VTXOs (`scaffold` or
  `vpack` mode via [libvpack-rs](https://github.com/jgmcalpine/libvpack-rs)).
- **Signed receipts** — mint/melt receipts record quote amounts and
  outcomes, signed (BIP-340) and anchored in the PoL epochs
  (`GET /v1/receipts/{quote_id}`). Bookkeeping failures can delay receipt
  issuance or anchoring. Receipts are the mint's own statements, not
  independent solvency attestations, and do not bind input proofs or change
  outputs. Quote ids are bearer secrets: anyone holding one can read its
  quote and recover its NUT-08 change (see
  [docs/reserve-settle-receipts.md](docs/reserve-settle-receipts.md)).

Full spec: [docs/trust-model.md](docs/trust-model.md)

## Production deployment (operator guide)

This repo ships **reference material** under `deploy/` — adapt to your environment:

| Path | Contents |
| ---- | -------- |
| `deploy/systemd/` | Example systemd unit for the mint binary |
| `deploy/cloudflared/` | Example Cloudflare Tunnel config (optional) |
| `deploy/cloudflare-pages/` | Static landing page deploy notes |
| `deploy/pi/` | Example bare-metal / edge notes (optional reference) |

Typical production layout:

1. Build release binary: `cargo build --release`
2. Run behind reverse proxy or tunnel with TLS termination
3. Point `[bitcoin].rpc_url` at your synced node (mainnet or signet)
4. Connect a real Ark ASP — signet via barkd ([docs/signet-asp.md](docs/signet-asp.md))
   or Arkade ([docs/arkade-asp.md](docs/arkade-asp.md)); set
   `[trust] vtxo_verify_mode = "vpack"` on mainnet
5. Set `signatory.backend = "remote"` and run **cdk-signatory** on a separate host
6. Expose `/transparency/summary` publicly for third-party reconciliation

Never commit RPC passwords, ASP keys, or tunnel tokens to git.

## Roadmap

| Milestone | Status |
| --------- | ------ |
| NUT HTTP scaffold + mock ASP | Done |
| VTXO inventory + refresh scheduler | Done |
| SignatoryPolicy + PoL epochs + OTS | Done |
| V-PACK verify at insert | Done |
| Signet ASP via barkd (`BarkdArkClient`) | Done (signet) |
| Arkade ASP client (`ArkadeArkClient`) | Done |
| CDK BDHKE + remote signatory (`BlindSigner`) | Done |
| Exit claim automation (barkd wallet API) | Done |
| Signet melt payout via barkd lightning pay | Done (signet) |
| NUT-08 change outputs for unused fee reserve | Done |
| Signed mint/melt receipts chained into PoL epochs | Done |
| Mainnet ASP hardening + melt at scale | Planned |
| NUT-07 proof state check (`/v1/checkstate`) | Done |
| NUT-12 DLEQ proofs on blind signatures | Done (local signer; remote pass-through untested) |
| NUT-20 signed quotes | Done |
| NUT-15 multi-path payments | Done (mock ASP only) |
| NUT-17 websocket notifications (`/v1/ws`) | Done |
| NUT-18 payment requests | Wallet-side NUT; no mint surface |
| NUT-21 clear auth | Done (opt-in via `[auth]`) |
| NUT-25 BOLT12 mint/melt | Done (mock ASP only) |
| User-delivered V-PACK at mint | Planned |
| PostgreSQL backend option | Planned |

## Open questions

Contributions and design discussion welcome on these:

1. Who pays Ark refresh fees — operator or users?
2. Mint-held vs user-held unilateral exit proofs?
3. Redemption policy when a VTXO expires before melt?
4. Dual backend (Ark + LN gateway) or Ark-only melts?
5. VTXO granularity — few large vs many small VTXOs?

## Contributing

Issues and PRs welcome. Please do not commit secrets or operator-specific
infrastructure details (hostnames, IPs, credentials) into the public tree.

```bash
cargo fmt
cargo clippy -- -D warnings
cargo test
```

## License

GNU Affero General Public License v3.0 or later — see [LICENSE](LICENSE).

If you run a **modified** version of this software as a **public network
service** (e.g. a mint API), AGPL requires you to offer corresponding source
to users interacting with that service.

Regulatory disclosures: [docs/DISCLAIMER.md](docs/DISCLAIMER.md)

## Links

- [Cashu NUTs](https://github.com/cashubtc/nuts)
- [Cashu CDK](https://github.com/cashubtc/cdk)
- [Ark protocol](https://ark-protocol.org/)
- [Signet ASP setup](docs/signet-asp.md) · [Signet operator runbook](docs/signet-operator-runbook.md) · [Arkade ASP setup](docs/arkade-asp.md)
- [PoL specification](https://gist.github.com/victorandre957/4f497d385e1fd9a47898480903f56b3e)
