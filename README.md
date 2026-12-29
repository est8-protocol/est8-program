# Est8 program

The Solana program behind Est8. It keeps a reserve in SOL for one existing token, shares a part of the trading fees with stakers, and pays out a part of the reserve when tokens are burned.

| | |
| --- | --- |
| Program | `3HTjMWTRWuYZUY7YWXWrGSAVqkszk4SXdu4iqwdQESTZ` on mainnet and devnet |
| Framework | Anchor 1.2.2 |
| Audit | None yet |
| Est8 token | Not launched. No reserve is open for it |

The program address is not a token. Reserves that the program holds for other tokens have nothing to do with Est8.

## What it does

| Instruction | Who | What |
| --- | --- | --- |
| `initialize` | upgrade authority | Opens the reserve of a token. The token must have no mint authority and no freeze authority |
| `pay_fee` | trader | Pays the fee of a trade, in SOL, into the fee vault |
| `collect_fees` | anybody | Splits the fee vault between the reserve, the stakers, the team and liquidity |
| `stake`, `unstake` | holder | A stake counts from the next Reward Window and unlocks when that window has ended |
| `claim` | staker | Pays the SOL earned in closed windows |
| `redeem` | holder | Burns tokens and pays their part of the reserve times the redemption rate |
| `close_window` | anybody | Closes a Reward Window that has ended |
| `set_settings`, `propose_authority`, `accept_authority` | authority | Changes the settings, or hands the authority over in two steps |

A Reward Window is eight hours long and starts at 00:00, 08:00 and 16:00 UTC.

```
floor per token = reserve SOL / token supply
redemption      = burned tokens x floor per token x redemption rate
```

## Limits and powers

- The total fee can never be set above 5%, and a redemption can never be set below 90%.
- The authority can pause trading fees, staking and redemption. Collecting, claiming and unstaking cannot be paused.
- Only `redeem` takes SOL out of the reserve. No instruction lets the authority withdraw it.
- The program can still be upgraded by its upgrade authority. An upgrade could change any of this.

## Check that this is the program on chain

Built with `cargo-build-sbf` 4.1.0 and platform-tools v1.54.

```bash
cargo build-sbf --arch v3
sha256sum target/deploy/est8.so

solana program dump -u mainnet-beta 3HTjMWTRWuYZUY7YWXWrGSAVqkszk4SXdu4iqwdQESTZ onchain.so
sha256sum onchain.so
```

Both print `646db491550931dffa5b5db571f0fc6a513e5f51d8d3bffaaa5140e046efd8f3`.
