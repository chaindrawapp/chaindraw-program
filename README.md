# ChainDraw — on-chain program

**ChainDraw** is a weekly draw that runs entirely on Solana. Tickets cost 1 USDC or 1 USDT, the winning code comes from verifiable randomness (ORAO VRF), and every rule, every cent and every winner can be checked on-chain. Part of every ticket goes to funding real-world projects (housing, agriculture and similar infrastructure).

- Website: https://chaindraw.app
- X: [@ChainDrawApp](https://x.com/ChainDrawApp) · Telegram: [t.me/ChainDrawApp](https://t.me/ChainDrawApp)

| | |
|---|---|
| Program ID (mainnet) | `5TUpP4hsu5Tnu6wrEh9iSbkkNLpdJHLDefYmqPWRr4ES` |
| Program ID (devnet) | `GavfGg8mD94EwtCbB7gyN7qHEsHLjr7BFBNCFtGTMd5L` |
| Framework | Anchor 0.32.1 |
| Randomness | ORAO VRF |
| NFTs | Metaplex Core |
| Tokens | USDC, USDT (SPL Token / Token-2022 interface) |

This repository contains the **program** (`programs/chaindraw`), its **IDL** (`idl/chaindraw.json`) and the **tests**. Code comments are in Portuguese.

## How a week works

```
open_round ─► create_page (every 240 tickets) ─► [players: buy_tickets]
   └─ Friday 18:00 UTC ─► close_round (fixes the seed)
        └─ ORAO VRF request with that seed
   └─ Friday 20:00 UTC ─► reveal (winning code) ─► settle_page × N ─► finalize(USDC) + finalize(USDT)
        └─► claim for each winning ticket ─► close_page (rent refunded)
   └─► open_round (next round)
```

Everything after the sales close is **permissionless**: anyone can call `close_round`, `reveal`, `settle_page`, `finalize`, `claim`, `sweep_unclaimed` and `close_page`. Our bot does it on schedule, but the draw never depends on our server being online or honest.

## Rules

| Rule | How it works |
|---|---|
| Ticket | 1 USDC or 1 USDT, with a 5-character code (`A-Z 0-9`, ~60.5M combinations). Up to 10 per transaction |
| 5/5 | Winners split the prize (60% of the pot) **plus** the accumulated jackpot |
| No 5/5, but 4/5 (same positions) | 4/5 winners split half of the prize; the other half goes to Reserves; the jackpot stays |
| No winners | The prize rolls over into the jackpot for the next week |
| Pot split | Set per round when it opens (currently 60% prize · 15% projects · 15% operations · 10% reserves). Rounding dust goes to Reserves |
| Currencies | USDC and USDT have separate pots, splits and jackpots |
| Unclaimed prizes | Paid automatically by our bot; after 90 days anything unpaid goes to Reserves |
| Supporter NFTs | Metaplex Core collections created by the program. Each tier has a price, a ticket discount (max 50%) and a max supply that **can only decrease** |
| Community Shop | `list_supporter` puts an NFT in escrow (PDA `["listing", asset]`), `cancel_listing` returns it, `buy_listing` pays 100% to the seller (no fee) and delivers the NFT. `max_price` protects the buyer |

## Why nobody can pick the winner

1. **Unpredictable seed.** The ORAO request seed is created in `close_round`, which can only run after sales close. It includes the hash of a recent slot, so nobody (including the admin) can know it while tickets can still be bought.
2. **Verifiable randomness.** The winning code is derived from the ORAO randomness account for that exact seed. The program checks the account owner, layout, seed and fulfilled state. Each character = `u64(randomness[i*8..i*8+8]) % 36`.
3. **Rules frozen per round.** Price and split are copied into the round when it opens; config changes only affect future rounds (there is a test for this).
4. **Restricted re-roll.** `reroll_seed` is admin-only, only 24 h after draw time, and **only if ORAO never fulfilled**. If the randomness already exists, it is rejected (`AlreadyFulfilled`).
5. **Fake NFTs are rejected.** The discount checks that the asset is Metaplex Core, owned by the buyer and from the right collection.
6. **Non-custodial vaults.** Ticket money sits in token accounts owned by the program's `authority` PDA. Only the program's rules can move it.

What the admin **can** change: destination wallets, the pause flag (blocks new sales, mints and rounds; never blocks closing, drawing or paying a running round), and price/calendar for future rounds.

## Accounts (PDAs)

| Account | Seeds |
|---|---|
| Config | `["config"]` |
| Authority (vault owner, collection authority) | `["authority"]` |
| Round | `["round", id]` |
| TicketPage (zero-copy, 240 entries) | `["page", round_id, index]` |
| Jackpot | `["jackpot"]` |
| Tier | `["tier", id]` |
| Listing | `["listing", asset]` |

## Build and test

Requirements: Rust, Solana CLI 2.3, platform-tools v1.54.

```bash
cargo test -p chaindraw --lib                                                      # pure logic (split, codes)
cargo-build-sbf --tools-version v1.54 --manifest-path programs/chaindraw/Cargo.toml  # devnet ID
cargo test -p chaindraw-tests                                                      # integration tests (LiteSVM)

# mainnet build (production Program ID)
cargo-build-sbf --tools-version v1.54 --manifest-path programs/chaindraw/Cargo.toml --features mainnet
```

`fixtures/` contains Metaplex Core and the Associated Token Account program, compiled from their official sources, **for tests only**. `mock-orao/` is a fake ORAO used **only** on a local validator (`scripts-local-validator.sh`) and must never be deployed.

## Security

The program has **not** had a professional third-party audit yet. If you find an issue, please read [SECURITY.md](SECURITY.md) and contact us privately.

## License

[MIT](LICENSE)
