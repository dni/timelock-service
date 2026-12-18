# Timelock Service

NIP-600 fidelity bond certificate service.

This service sells encrypted fidelity bond certificates backed by Bitcoin
timelocked UTXOs. It is a single Rust binary (axum, SQLite) that also serves
the SolidJS frontend, and exposes an HTTP API for listing available bonds,
creating Lightning invoices through LNbits, and releasing certificate material
after payment.

## What It Does

- Derives BIP46 timelocked P2WSH addresses from a service HD wallet.
- Lets admins create bonds directly, each backed by a single timelocked UTXO
  with a configurable number of slots.
- Lets users request a certificate slot for a Nostr public key.
- Creates an LNbits invoice using a freshly generated Lightning preimage.
- Encrypts certificate data with AES-256-GCM using that preimage as the key.
- Marks orders paid from an LNbits webhook and exposes the encrypted certificate
  for client-side decryption.

The encrypted certificate is safe to return with the invoice because only the
payer receives the Lightning payment preimage needed to decrypt it. After
payment, the user copies the preimage from their wallet into the browser. The
browser decrypts the certificate locally, then the user can publish their own
NIP-600 event.

## Migrating from the Python backend

The Python/FastAPI backend is deprecated and removed as of v0.2.0; the last
Python version is commit `83dad1a`. The Rust backend is a drop-in replacement:

- same HTTP API and JSON responses, same `.env`, same `timelock.db` (no migration)
- `make run` no longer overrides the container command; the port comes from
  `PORT` (the Makefile sets 6011)
- `/docs` (FastAPI's generated API page) is gone
- a missing `X-Admin-Key` header now returns 401 instead of 422
- `seed_bonds.py` moved to `scripts/` (`make seed`)

## Requirements

- Rust 1.88+ (or just Docker)
- SQLite (bundled; nothing to install)
- LNbits wallet with invoice API access

## Configuration

Configuration is loaded from environment variables and `.env` in the working
directory (variables already set in the environment win).

```env
BIP46_XPRV=xprv...
BIP46_XPUB=xpub...

LNBITS_URL=https://lnbits.example.com
LNBITS_INVOICE_KEY=...
LNBITS_WEBHOOK_SECRET=...

ADMIN_API_KEY=change-me
PREIMAGE_ENCRYPTION_KEY=64_hex_chars_for_32_bytes

DATABASE_URL=sqlite:./data/timelock.db
DEFAULT_FEE_RATE=0.10
INVOICE_EXPIRY_SECONDS=600
SERVICE_BASE_URL=https://timelock.example.com

# optional
HOST=0.0.0.0
PORT=8000
STATIC_DIR=/app/static   # built frontend, served at / when present
RUST_LOG=info
```

Notes:

- `PREIMAGE_ENCRYPTION_KEY` must be 64 hex characters (32 bytes). It encrypts
  stored Lightning preimages at rest.
- `SERVICE_BASE_URL` is used to build the LNbits payment webhook URL
  (`/api/v1/webhook/payment?secret=...`).
- `DATABASE_URL` must be SQLite. The old `sqlite+aiosqlite:///./data/timelock.db`
  form from the Python version is still accepted, and a database created by the
  Python version is used as-is.
- `DEFAULT_FEE_RATE` applies when a create-bond request has no `fee_rate`.
- The app creates tables on startup. There are no migrations.

## Local Development

```bash
cd backend
cargo run                      # API on http://localhost:8000

cd frontend
npm ci && npm run dev          # frontend dev server
```

With Docker, as deployed:

```bash
make build    # image: frontend + backend binary on debian:trixie-slim
make run      # port 6011, database in backend/data/
make seed     # creates three test bonds with fake UTXOs (admin API)
```

## API Overview

### Public Endpoints

List bonds available for purchase:

```bash
curl http://localhost:8000/api/v1/bonds
```

Request a certificate slot:

```bash
curl -X POST http://localhost:8000/api/v1/bond/request \
  -H 'Content-Type: application/json' \
  -d '{"bond_id": "bond-uuid", "npub": "npub1..."}'
```

Response fields:

- `invoice` — Lightning invoice to pay
- `payment_hash` — LNbits payment hash / checking ID
- `encrypted_cert`, `cert_nonce` — encrypted certificate delivered with the
  invoice (safe to return pre-payment; decryption requires the preimage)
- `timelocked_address`, `bond_expiry` — BIP46 address and UNIX expiry timestamp

Poll order status:

```bash
curl http://localhost:8000/api/v1/bond/{order_id}
```

When `state` is `PAID`, ask the user for the Lightning payment preimage from
their wallet. Decrypt `encrypted_cert` with AES-256-GCM using the preimage as
the 32-byte key and `cert_nonce` as the nonce. The decrypted JSON contains
`beneficiary_pubkey`, `cert_sig`, `utxo`, `timelock_index`, and `expiry` — the
fields needed to assemble and publish the NIP-600 event.

Other order endpoints:

```text
WS   /api/v1/bond/{order_id}/ws         pushes the status on every change, closes when PAID/EXPIRED
POST /api/v1/bond/{order_id}/refresh    asks LNbits directly whether the invoice is paid
GET  /api/v1/bond/{order_id}/preimage   the payment preimage, once PAID
```

### Admin Endpoints

All admin endpoints require:

```
X-Admin-Key: $ADMIN_API_KEY
```

**Create a bond** — derives the BIP46 address immediately:

```bash
curl -X POST http://localhost:8000/api/v1/admin/bonds \
  -H "X-Admin-Key: $ADMIN_API_KEY" \
  -H 'Content-Type: application/json' \
  -d '{
    "name": "12-month bond",
    "description": "12 month fidelity bond",
    "max_slots": 10,
    "bond_sats": 1000000,
    "timelock_duration_months": 12,
    "fee_rate": 0.10
  }'
```

Supply `timelock_index` (0–959) instead of `timelock_duration_months` to pin a
specific BIP46 index.

The response includes `timelocked_address`. Send `bond_sats` to that address
on-chain, then record the UTXO.

**Record a funded UTXO** — activates the bond for sale immediately:

```bash
curl -X POST http://localhost:8000/api/v1/admin/bonds/{bond_id}/record-utxo \
  -H "X-Admin-Key: $ADMIN_API_KEY" \
  -H 'Content-Type: application/json' \
  -d '{"txid": "...", "vout": 0, "sats": 1000000}'
```

**List / inspect bonds:**

```bash
curl http://localhost:8000/api/v1/admin/bonds \
  -H "X-Admin-Key: $ADMIN_API_KEY"

curl http://localhost:8000/api/v1/admin/bonds/{bond_id} \
  -H "X-Admin-Key: $ADMIN_API_KEY"
```

**List orders:**

```bash
curl http://localhost:8000/api/v1/admin/orders \
  -H "X-Admin-Key: $ADMIN_API_KEY"
```

### Webhook

Each invoice is created with its webhook set to:

```
POST /api/v1/webhook/payment?secret=$LNBITS_WEBHOOK_SECRET
```

The secret is also accepted as an `X-Api-Key` header. The JSON body must
contain `payment_hash` or `checking_id` (also nested under `payment`/`data`).
The service additionally follows the LNbits wallet websocket, so payments are
picked up even when the webhook can't reach it. On receipt the
service transitions the matching order from `PENDING_PAYMENT` to `PAID`.

## Lifecycle

1. Admin creates a bond → receives a BIP46 timelocked address.
2. Admin sends `bond_sats` to that address on-chain.
3. Admin calls `record-utxo` → bond becomes `AVAILABLE`.
4. User calls `POST /bond/request` with `bond_id` and Nostr pubkey.
5. Service reserves a slot, signs certificate data, encrypts it with the
   generated preimage, and returns the invoice plus encrypted certificate.
6. User pays the invoice.
7. The LNbits webhook (or wallet websocket) marks the order `PAID`.
8. User polls order status until `PAID`, then decrypts the certificate locally
   with the payment preimage.
9. User signs and publishes the NIP-600 event with their own Nostr key.

Pending orders expire after `INVOICE_EXPIRY_SECONDS`; the background expiry job
marks them `EXPIRED` and returns the slot to the bond.

## States

Bond statuses:

| Status            | Meaning                                      |
|-------------------|----------------------------------------------|
| `PENDING_FUNDING` | Created but UTXO not yet recorded            |
| `AVAILABLE`       | Funded and selling slots                     |
| `FULL`            | All slots reserved or sold                   |
| `EXPIRED`         | Bond locktime has passed                     |

Order states:

| State             | Meaning                                      |
|-------------------|----------------------------------------------|
| `PENDING_PAYMENT` | Invoice created, slot reserved               |
| `PAID`            | Payment confirmed, certificate available     |
| `EXPIRED`         | Invoice expired, slot returned to bond       |

## Testing

```bash
make test     # cargo test in backend/
```

Unit tests cover BIP46 derivation against the official BIP46 test vectors,
certificate signatures (pinned byte-for-byte to the previous Python output),
AES-GCM compatibility with data the Python version stored, Nostr pubkey
normalization and LNbits payload parsing. `backend/tests/api.rs` runs the real
HTTP server against a fake LNbits: bond creation, ordering, webhook payment,
certificate decryption and re-keying, slot accounting, expiry and the websocket.

## Security Notes

- Keep `BIP46_XPRV`, `PREIMAGE_ENCRYPTION_KEY`, LNbits keys, and `ADMIN_API_KEY`
  secret. Together they control fund access and certificate issuance.
- Back up the database and HD wallet material together. Stored encrypted
  preimages require `PREIMAGE_ENCRYPTION_KEY` to recover.
- CORS is currently open to all origins.
- Admin authentication is a static header key; put the service behind a reverse
  proxy and restrict admin routes to trusted networks.

## Implementation Notes

- BIP46 indexes map month-by-month from January 2020 (index `0`) through
  December 2099 (index `959`).
- The private signing derivation path is `m/84h/0h/0h/2/{index}`.
- Relays recover the Bitcoin pubkey from `cert_sig` and derive the expected
  timelocked address; the published NIP-600 event does not include an xpub.
- Certificates are signed over:

  ```
  fidelity-bond-cert|{npub_hex}|{expiry}
  ```

- Certificate payloads contain `beneficiary_pubkey`, `cert_sig`, `utxo`,
  `timelock_index`, and `expiry`. The published NIP-600 event uses
  `beneficiary_pubkey` for both the `d` and `p` tags.
- The `bitcoin` crate handles BIP32 derivation, P2WSH addresses and
  secp256k1 signing; the witness script is built byte-for-byte like the `bip46`
  reference library.
